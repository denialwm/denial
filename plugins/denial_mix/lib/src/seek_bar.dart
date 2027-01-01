import 'dart:async';
import 'dart:math' as math;

import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/theme_engine.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';

/// The played part is a wave that moves while the track plays and lies flat
/// while it does not.
final class WaveSeekBar implements ShellComponent {
  const WaveSeekBar();

  @override
  String get id => 'denial_mix.wave';

  @override
  String name(BuildContext context) => context.l10n.themeStyleWave;

  @override
  ShellChange get change => ShellPieces.mediaSeekBar.draw(_build);

  Widget _build(
    BuildContext context,
    ShellPieceContext<MediaSeekBarFacts> piece,
  ) => _Wave(facts: piece.facts);
}

/// A thicker bar whose played part glows toward the position.
final class GlowSeekBar implements ShellComponent {
  const GlowSeekBar();

  @override
  String get id => 'denial_mix.glow';

  @override
  String name(BuildContext context) => context.l10n.themeStyleGlow;

  @override
  ShellChange get change => ShellPieces.mediaSeekBar.draw(_build);

  Widget _build(
    BuildContext context,
    ShellPieceContext<MediaSeekBarFacts> piece,
  ) => _bar(context, piece.facts, thickness: 6, glow: 6);
}

/// A thin line without a thumb, thicker under the finger.
final class SlimSeekBar implements ShellComponent {
  const SlimSeekBar();

  @override
  String get id => 'denial_mix.slim';

  @override
  String name(BuildContext context) => context.l10n.themeStyleSlim;

  @override
  ShellChange get change => ShellPieces.mediaSeekBar.draw(_build);

  Widget _build(
    BuildContext context,
    ShellPieceContext<MediaSeekBarFacts> piece,
  ) => _bar(context, piece.facts, thickness: piece.facts.held ? 6 : 2);
}

Widget _bar(
  BuildContext context,
  MediaSeekBarFacts facts, {
  required double thickness,
  double glow = 0,
}) => CustomPaint(
  size: Size.infinite,
  painter: _SeekBarPainter(
    fraction: facts.fraction,
    played: ShellTheme.of(context).accent,
    rest: context.shellColors.surfaceContainerHighest,
    thickness: thickness,
    glow: glow,
  ),
);

class _Wave extends StatefulWidget {
  const _Wave({required this.facts});

  final MediaSeekBarFacts facts;

  @override
  State<_Wave> createState() => _WaveState();
}

class _WaveState extends State<_Wave> {
  /// The wave is slow: a third of the frames of a fast screen are enough.
  static const _step = Duration(milliseconds: 33);
  static const _radiansPerSecond = 3.0;

  final _phase = ValueNotifier<double>(0);
  Timer? _timer;

  bool get _waves => widget.facts.playing && !widget.facts.held;

  /// Moves the wave only while it shows.
  void _sync() {
    final moves =
        _waves &&
        TickerMode.valuesOf(context).enabled &&
        !liquidMotionReducedOf(context) &&
        !liquidMotionSubtleOf(context);
    if (!moves) {
      _timer?.cancel();
      _timer = null;
    } else {
      _timer ??= Timer.periodic(_step, (_) {
        final step = _radiansPerSecond * _step.inMilliseconds / 1000;
        _phase.value = (_phase.value + step) % (2 * math.pi);
      });
    }
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _sync();
  }

  @override
  void didUpdateWidget(_Wave oldWidget) {
    super.didUpdateWidget(oldWidget);
    _sync();
  }

  @override
  void dispose() {
    _timer?.cancel();
    _phase.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final played = ShellTheme.of(context).accent;
    final rest = context.shellColors.surfaceContainerHighest;
    return RepaintBoundary(
      child: TweenAnimationBuilder<double>(
        tween: Tween<double>(end: _waves ? 1 : 0),
        duration: MediaQuery.disableAnimationsOf(context)
            ? Duration.zero
            : const Duration(milliseconds: 250),
        builder: (context, height, _) => CustomPaint(
          size: Size.infinite,
          painter: _SeekBarPainter(
            fraction: widget.facts.fraction,
            played: played,
            rest: rest,
            thickness: 4,
            wave: height,
            phase: _phase,
            thumb: widget.facts.seekable,
          ),
        ),
      ),
    );
  }
}

class _SeekBarPainter extends CustomPainter {
  _SeekBarPainter({
    required this.fraction,
    required this.played,
    required this.rest,
    required this.thickness,
    this.glow = 0,
    this.wave = 0,
    this.phase,
    this.thumb = false,
  }) : super(repaint: phase);

  final double fraction;
  final Color played;
  final Color rest;
  final double thickness;

  /// How far the light reaches around the played part.
  final double glow;

  /// The height of the wave, 0 flat and 1 full.
  final double wave;
  final ValueListenable<double>? phase;

  /// An upright mark at the position.
  final bool thumb;

  /// The bar's height the sizes here are for.
  static const double _height = 32;
  static const double _waveHeight = 3.5;
  static const double _waveLength = 30;

  @override
  void paint(Canvas canvas, Size size) {
    final unit = size.height / _height;
    final middle = size.height / 2;
    final stroke = thickness * unit;
    final start = stroke / 2;
    final end = math.max(start, size.width - stroke / 2);
    final head = start + (end - start) * fraction;
    final line = Paint()
      ..style = PaintingStyle.stroke
      ..strokeCap = StrokeCap.round
      ..strokeWidth = stroke;
    if (head < end) {
      canvas.drawLine(
        Offset(head, middle),
        Offset(end, middle),
        line..color = rest,
      );
    }
    line.color = played;
    final height = wave * _waveHeight * unit;
    if (height < 0.1) {
      if (glow > 0) {
        canvas.drawLine(
          Offset(math.max(start, head - size.width * 0.3), middle),
          Offset(head, middle),
          Paint()
            ..strokeCap = StrokeCap.round
            ..strokeWidth = stroke
            ..color = played.withValues(alpha: 0.7)
            ..maskFilter = MaskFilter.blur(BlurStyle.normal, glow * unit),
        );
      }
      canvas.drawLine(Offset(start, middle), Offset(head, middle), line);
    } else {
      final path = Path();
      final turn = 2 * math.pi / (_waveLength * unit);
      final offset = phase?.value ?? 0;
      // Flat at the start and at the position, so both ends stay on the line.
      double at(double x) {
        final ends = math.min(x - start, head - x) / (_waveLength * unit / 2);
        return middle +
            math.sin(x * turn - offset) * height * ends.clamp(0.0, 1.0);
      }

      path.moveTo(start, at(start));
      for (var x = start; x < head; x += 2) {
        path.lineTo(x, at(x));
      }
      path.lineTo(head, middle);
      canvas.drawPath(path, line..strokeJoin = StrokeJoin.round);
    }
    if (thumb) {
      canvas.drawLine(
        Offset(head, middle - 7 * unit),
        Offset(head, middle + 7 * unit),
        line,
      );
    }
  }

  @override
  bool shouldRepaint(_SeekBarPainter old) =>
      old.fraction != fraction ||
      old.played != played ||
      old.rest != rest ||
      old.thickness != thickness ||
      old.glow != glow ||
      old.wave != wave ||
      old.phase != phase ||
      old.thumb != thumb;
}
