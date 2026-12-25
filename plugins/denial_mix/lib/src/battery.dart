import 'dart:math' as math;

import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/theme_engine.dart';
import 'package:denial_flutter_sdk/tokens.dart';
import 'package:flutter/widgets.dart';
import 'package:material_ui/material_ui.dart' show Icons;

/// The charge as a ring, with a bolt in it while charging and a plug while the
/// charger runs the device.
final class RingBattery implements ShellComponent {
  const RingBattery();

  @override
  String get id => 'denial_mix.ring';

  @override
  String name(BuildContext context) => context.l10n.themeStyleRing;

  @override
  ShellPieceDrawing get drawing => ShellPieces.battery.draw(_build);

  Widget _build(BuildContext context, ShellPieceContext<BatteryFacts> piece) {
    final facts = piece.facts;
    final status = facts.status;
    final capacity = status.capacity;
    final height = facts.height;
    final color = status.charging
        ? ShellTelemetryColors.chargingVooc
        : status.held
        ? ShellTelemetryColors.held
        : facts.low
        ? ShellTelemetryColors.danger
        : facts.color;
    final symbol = status.charging
        ? Icons.bolt_rounded
        : status.held
        ? Icons.power_rounded
        : null;
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        if (facts.showPercent) ...[
          Text(
            capacity == null
                ? context.l10n.batteryCapacityUnavailable
                : context.l10n.percentCompact(capacity),
            maxLines: 1,
            softWrap: false,
            style: ShellText.base.copyWith(
              color: facts.low ? color : facts.color,
              fontSize: height * 14 / 13,
              height: 1,
              fontWeight: FontWeight.w700,
              letterSpacing: 0,
              fontFeatures: const [FontFeature.tabularFigures()],
            ),
          ),
          SizedBox(width: height * 0.27),
        ],
        SizedBox.square(
          dimension: height,
          child: CustomPaint(
            painter: _RingPainter(
              level: (capacity ?? 0) / 100,
              color: color,
              rest: facts.color.withValues(alpha: 0.3),
            ),
            child: symbol == null
                ? null
                : Center(
                    child: Icon(symbol, size: height * 0.68, color: color),
                  ),
          ),
        ),
      ],
    );
  }
}

class _RingPainter extends CustomPainter {
  const _RingPainter({
    required this.level,
    required this.color,
    required this.rest,
  });

  final double level;
  final Color color;
  final Color rest;

  @override
  void paint(Canvas canvas, Size size) {
    final stroke = size.shortestSide * 0.17;
    final ring = (Offset.zero & size).deflate(stroke / 2);
    final line = Paint()
      ..style = PaintingStyle.stroke
      ..strokeWidth = stroke;
    canvas
      ..drawOval(ring, line..color = rest)
      ..drawArc(
        ring,
        -math.pi / 2,
        2 * math.pi * level.clamp(0.0, 1.0),
        false,
        line..color = color,
      );
  }

  @override
  bool shouldRepaint(_RingPainter old) =>
      old.level != level || old.color != color || old.rest != rest;
}
