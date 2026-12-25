import 'dart:async';
import 'dart:math' as math;

import 'package:denial_flutter_sdk/controls.dart' show RangeBar;
import 'package:denial_flutter_sdk/effects.dart';
import 'package:denial_flutter_sdk/glass_configuration.dart'
    show ShellTransparencyMode;
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/tokens.dart';
import 'package:flutter/widgets.dart';

/// The sizes of the island as a pill, from its height.
@immutable
class IslandMetrics {
  const IslandMetrics(this.height);

  final double height;

  /// Kept free in the middle for the camera.
  double get camera => height * 0.9;

  /// One side of the pill, for a symbol or for a few digits.
  double get narrow => height;
  double get wide => height * 1.55;

  double width(double side) => side * 2 + camera;

  double get symbol => height * 0.55;
  double get cover => height * 0.66;

  TextStyle text(Color color) => ShellText.base.copyWith(
    color: color,
    fontSize: height * 0.4,
    height: 1.1,
    fontWeight: FontWeight.w700,
    fontFeatures: const [FontFeature.tabularFigures()],
  );
}

/// The island as a pill: something on either side of the camera.
class IslandPill extends StatelessWidget {
  const IslandPill({
    super.key,
    required this.metrics,
    required this.side,
    required this.leading,
    required this.trailing,
    this.words = false,
  });

  final IslandMetrics metrics;

  /// How wide each side of the camera is.
  final double side;
  final Widget leading;
  final Widget trailing;

  /// Whether [trailing] is text. A symbol is in the middle of the pill's round
  /// end, but text can be wider than that and has to keep off the edge.
  final bool words;

  @override
  Widget build(BuildContext context) {
    final height = metrics.height;
    Widget end(
      AlignmentGeometry alignment,
      Widget child, {
      bool words = false,
    }) {
      final fitted = FittedBox(fit: BoxFit.scaleDown, child: child);
      return SizedBox(
        width: side,
        height: height,
        child: Align(
          alignment: alignment,
          child: words
              ? Padding(
                  padding: EdgeInsetsDirectional.only(end: side * 0.18),
                  child: fitted,
                )
              : ConstrainedBox(
                  constraints: BoxConstraints(
                    minWidth: height,
                    maxHeight: height,
                  ),
                  child: Center(widthFactor: 1, child: fitted),
                ),
        ),
      );
    }

    return SizedBox(
      width: metrics.width(side),
      height: height,
      child: Row(
        children: [
          end(AlignmentDirectional.centerStart, leading),
          SizedBox(width: metrics.camera),
          end(AlignmentDirectional.centerEnd, trailing, words: words),
        ],
      ),
    );
  }
}

/// A card with a symbol, a title, a line below it and buttons.
class IslandCard extends StatelessWidget {
  const IslandCard({
    super.key,
    required this.symbol,
    this.onGlass = false,
    required this.title,
    this.detail,
    this.below,
    this.buttons = const [],
  });

  final Widget symbol;

  /// Whether [symbol] is drawn for the glass, and not for the black of the pill.
  final bool onGlass;
  final String title;
  final Widget? detail;
  final Widget? below;
  final List<Widget> buttons;

  @override
  Widget build(BuildContext context) {
    final colors = context.shellColors;
    return Padding(
      padding: const EdgeInsets.fromLTRB(20, 8, 16, 18),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          Row(
            children: [
              Container(
                width: 48,
                height: 48,
                alignment: Alignment.center,
                decoration: BoxDecoration(
                  color: onGlass ? _control(context) : const Color(0xff000000),
                  shape: BoxShape.circle,
                ),
                child: symbol,
              ),
              const SizedBox(width: 12),
              Expanded(
                child: Column(
                  mainAxisSize: MainAxisSize.min,
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      title,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: ShellText.base.copyWith(
                        color: colors.textPrimary,
                        fontSize: 18,
                        height: 1.2,
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                    if (detail case final detail?)
                      DefaultTextStyle.merge(
                        style: detailStyle(context),
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        child: detail,
                      ),
                  ],
                ),
              ),
              for (final button in buttons) ...[
                const SizedBox(width: 10),
                button,
              ],
            ],
          ),
          if (below case final below?) ...[const SizedBox(height: 14), below],
        ],
      ),
    );
  }

  static TextStyle detailStyle(BuildContext context) => ShellText.base.copyWith(
    color: context.shellColors.textSecondary,
    fontSize: 16,
    height: 1.3,
    fontWeight: FontWeight.w500,
    fontFeatures: const [FontFeature.tabularFigures()],
  );
}

bool islandIsGlass(ShellThemeData theme) =>
    theme.transparencyMode == ShellTransparencyMode.glass;

/// The fill of a button on a card, as on Denial's notifications.
Color _control(BuildContext context) {
  final theme = context.shellTheme;
  final fill = context.shellColors.surfaceContainerHighest;
  return islandIsGlass(theme) ? theme.cardColor(fill) : fill;
}

/// The glass Denial's own cards on a phone are made of, in the space it gets.
class IslandGlass extends StatelessWidget {
  const IslandGlass({super.key, required this.corner});

  final double corner;

  @override
  Widget build(BuildContext context) {
    final theme = context.shellTheme;
    final colors = context.shellColors;
    return LayoutBuilder(
      builder: (context, constraints) {
        // Whole numbers: the theme keeps the glass it made for each radius.
        final radius = BorderRadius.circular(
          math
              .min(corner, constraints.biggest.shortestSide / 2)
              .roundToDouble(),
        );
        return ShellBackdropBlur(
          blur: theme.effectivePanelOpacity < 1,
          separateChild: true,
          borderRadius: radius,
          child: DecoratedBox(
            decoration: BoxDecoration(
              gradient: theme.cardGradient(
                colors.panelBackground,
                colors.panelBackgroundBottom,
              ),
              borderRadius: radius,
            ),
          ),
        );
      },
    );
  }
}

class IslandButton extends StatelessWidget {
  const IslandButton({
    super.key,
    required this.label,
    required this.onTap,
    this.ends = false,
  });

  final String label;
  final VoidCallback? onTap;

  /// It ends what the island shows.
  final bool ends;

  @override
  Widget build(BuildContext context) => Semantics(
    button: true,
    enabled: onTap != null,
    child: GestureDetector(
      behavior: HitTestBehavior.opaque,
      onTap: onTap,
      child: Container(
        height: 52,
        constraints: const BoxConstraints(minWidth: 72),
        padding: const EdgeInsets.symmetric(horizontal: 20),
        alignment: Alignment.center,
        decoration: BoxDecoration(
          color: ends ? ShellTelemetryColors.danger : _control(context),
          borderRadius: BorderRadius.circular(26),
        ),
        child: Text(
          label,
          maxLines: 1,
          style: ShellText.base.copyWith(
            color: ends
                ? const Color(0xff000000)
                : context.shellColors.textPrimary,
            fontSize: 16,
            height: 1.2,
            fontWeight: FontWeight.w700,
          ),
        ),
      ),
    ),
  );
}

/// How bright the flashlight is.
class IslandLevel extends StatelessWidget {
  const IslandLevel({
    super.key,
    required this.value,
    required this.onChanged,
    required this.onChangeEnd,
  });

  final double value;
  final ValueChanged<double> onChanged;
  final ValueChanged<double> onChangeEnd;

  @override
  Widget build(BuildContext context) => RangeBar(
    value: value,
    height: 48,
    activeColor: context.shellTheme.accent,
    inactiveColor: _control(context),
    onChanged: onChanged,
    onChangeEnd: onChangeEnd,
  );
}

/// The time since [since], counting.
class IslandElapsed extends StatefulWidget {
  const IslandElapsed({super.key, required this.since, this.style});

  final DateTime since;
  final TextStyle? style;

  @override
  State<IslandElapsed> createState() => _IslandElapsedState();
}

class _IslandElapsedState extends State<IslandElapsed> {
  Timer? _next;
  bool _shown = true;

  Duration get _elapsed {
    final elapsed = DateTime.now().difference(widget.since);
    return elapsed.isNegative ? Duration.zero : elapsed;
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _shown = TickerMode.valuesOf(context).enabled;
    _schedule();
  }

  void _schedule() {
    _next?.cancel();
    _next = null;
    if (!_shown) return;
    final past = _elapsed.inMilliseconds % 1000;
    _next = Timer(Duration(milliseconds: 1005 - past), () {
      setState(() {});
      _schedule();
    });
  }

  @override
  void dispose() {
    _next?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) =>
      Text(formatElapsed(_elapsed), maxLines: 1, style: widget.style);
}

String formatElapsed(Duration elapsed) {
  String two(int value) => value.toString().padLeft(2, '0');
  final minutes = elapsed.inMinutes % 60, seconds = elapsed.inSeconds % 60;
  return elapsed.inHours > 0
      ? '${elapsed.inHours}:${two(minutes)}:${two(seconds)}'
      : '$minutes:${two(seconds)}';
}

/// Four bars that move while something plays.
///
/// They step fifteen times a second instead of on every frame of the screen:
/// music can play for hours, and each step draws the screen again.
class IslandBars extends StatefulWidget {
  const IslandBars({
    super.key,
    required this.moving,
    required this.size,
    required this.color,
  });

  final bool moving;
  final double size;
  final Color color;

  static const Duration step = Duration(microseconds: 66667);

  @override
  State<IslandBars> createState() => _IslandBarsState();
}

class _IslandBarsState extends State<IslandBars> {
  final ValueNotifier<double> _time = ValueNotifier(0);
  Timer? _timer;
  bool _shown = true;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _shown =
        TickerMode.valuesOf(context).enabled && !liquidMotionReducedOf(context);
    _sync();
  }

  @override
  void didUpdateWidget(IslandBars oldWidget) {
    super.didUpdateWidget(oldWidget);
    _sync();
  }

  void _sync() {
    if (widget.moving && _shown) {
      _timer ??= Timer.periodic(IslandBars.step, (_) {
        _time.value +=
            IslandBars.step.inMicroseconds / Duration.microsecondsPerSecond;
      });
    } else {
      _timer?.cancel();
      _timer = null;
    }
  }

  @override
  void dispose() {
    _timer?.cancel();
    _time.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => RepaintBoundary(
    child: CustomPaint(
      size: Size.square(widget.size),
      painter: _BarsPainter(_time, widget.moving, widget.color),
    ),
  );
}

class _BarsPainter extends CustomPainter {
  _BarsPainter(this.time, this.moving, this.color) : super(repaint: time);

  final ValueNotifier<double> time;
  final bool moving;
  final Color color;

  static const List<(double, double, double)> _waves = [
    (7.1, 11.3, 0.0),
    (9.7, 5.9, 1.9),
    (6.3, 12.7, 3.1),
    (8.9, 7.7, 4.6),
  ];

  @override
  void paint(Canvas canvas, Size size) {
    final gap = size.width / 11;
    final width = gap * 2;
    final paint = Paint()..color = color;
    for (final (index, (first, second, phase)) in _waves.indexed) {
      final beat = moving
          ? (math.sin(time.value * first + phase) +
                        math.sin(time.value * second + phase * 2)) /
                    4 +
                0.5
          : 0.0;
      final height = math.max(width, size.height * (0.2 + 0.7 * beat));
      canvas.drawRRect(
        RRect.fromRectAndRadius(
          Rect.fromLTWH(
            index * (width + gap),
            (size.height - height) / 2,
            width,
            height,
          ),
          Radius.circular(width / 2),
        ),
        paint,
      );
    }
  }

  @override
  bool shouldRepaint(_BarsPainter oldDelegate) =>
      oldDelegate.moving != moving || oldDelegate.color != color;
}
