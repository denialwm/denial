import 'dart:math' as math;

import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/theme_engine.dart';
import 'package:denial_flutter_sdk/tokens.dart';
import 'package:flutter/widgets.dart';

/// A clock with hands, over the date and the battery. Thin lines only: the
/// always-on picture shows it too.
final class DialClock implements ShellComponent {
  const DialClock();

  @override
  String get id => 'denial_mix.dial';

  @override
  String name(BuildContext context) => context.l10n.themeStyleDial;

  @override
  ShellPieceDrawing get drawing => ShellPieces.lockClock.draw(_build);

  Widget _build(BuildContext context, ShellPieceContext<LockClockFacts> piece) {
    final facts = piece.facts;
    final now = facts.clock.now;
    final power = facts.clock.power;
    final capacity = power.capacity;
    final caption = facts.caption;
    Widget part(HomeClockPart kind, Widget child) => Visibility(
      visible: facts.parts.contains(kind),
      maintainState: true,
      maintainAnimation: true,
      maintainSize: true,
      child: child,
    );
    Text line(String text) => Text(
      text,
      maxLines: 1,
      softWrap: false,
      style: ShellText.base.copyWith(
        color: ShellMediaColors.lightForeground,
        fontSize: 18,
        height: 1.35,
        fontWeight: FontWeight.w500,
        letterSpacing: 0,
      ),
    );
    return LayoutBuilder(
      builder: (context, box) {
        final dial = math
            .min(box.maxWidth * 0.62, box.maxHeight * 0.72)
            .clamp(96.0, 260.0)
            .toDouble();
        return FittedBox(
          fit: BoxFit.scaleDown,
          alignment: facts.place == LockClockPlace.desktop
              ? Alignment.centerLeft
              : Alignment.center,
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              part(
                HomeClockPart.time,
                Semantics(
                  label: localizedTime(context, now),
                  child: CustomPaint(
                    size: Size.square(dial),
                    painter: _DialPainter(hour: now.hour, minute: now.minute),
                  ),
                ),
              ),
              const SizedBox(height: 14),
              part(
                HomeClockPart.date,
                Column(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    if (caption != null) line(caption),
                    line(localizedLongDate(context, now)),
                  ],
                ),
              ),
              if (facts.showStatus && capacity != null)
                part(
                  HomeClockPart.status,
                  line(context.l10n.percentCompact(capacity)),
                ),
            ],
          ),
        );
      },
    );
  }
}

class _DialPainter extends CustomPainter {
  const _DialPainter({required this.hour, required this.minute});

  final int hour;
  final int minute;

  @override
  void paint(Canvas canvas, Size size) {
    final center = size.center(Offset.zero);
    final radius = size.shortestSide / 2;
    Offset at(double turn, double distance) =>
        center +
        Offset.fromDirection(2 * math.pi * turn - math.pi / 2, distance);
    Paint line(double width, Color color) => Paint()
      ..strokeCap = StrokeCap.round
      ..strokeWidth = radius * width
      ..color = color;
    for (var mark = 0; mark < 12; mark++) {
      final quarter = mark % 3 == 0;
      canvas.drawLine(
        at(mark / 12, radius * (quarter ? 0.86 : 0.91)),
        at(mark / 12, radius * 0.97),
        line(
          quarter ? 0.03 : 0.018,
          quarter
              ? ShellMediaColors.lightForeground
              : ShellMediaColors.lightForegroundTertiary,
        ),
      );
    }
    canvas
      ..drawLine(
        center,
        at((hour % 12 + minute / 60) / 12, radius * 0.5),
        line(0.06, ShellMediaColors.lightForeground),
      )
      ..drawLine(
        center,
        at(minute / 60, radius * 0.76),
        line(0.035, ShellMediaColors.lightForeground),
      );
  }

  @override
  bool shouldRepaint(_DialPainter old) =>
      old.hour != hour || old.minute != minute;
}
