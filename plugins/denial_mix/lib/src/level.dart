import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/theme_engine.dart';
import 'package:denial_flutter_sdk/tokens.dart';
import 'package:flutter/widgets.dart';

/// A slim bar with its symbol: lying where a desktop shows the level, upright
/// at the edge of a phone.
final class SlimLevel implements ShellComponent {
  const SlimLevel();

  @override
  String get id => 'denial_mix.slimLevel';

  @override
  String name(BuildContext context) => context.l10n.themeStyleSlim;

  @override
  ShellPieceDrawing get drawing => ShellPieces.levelOverlay.draw(_build);

  /// The bar's thickness, and the room its back leaves around it.
  static const double _thickness = 8;
  static const double _room = 14;
  static const double _symbol = 20;
  static const double _longest = 320;

  Widget _build(
    BuildContext context,
    ShellPieceContext<LevelOverlayFacts> piece,
  ) {
    final facts = piece.facts;
    final place = facts.place;
    final upright = place.height > place.width;
    const breadth = _symbol + 2 * _room;
    // Upright, the bar is as long as the place, where the finger sets it, and
    // the symbol stands below.
    final back = upright
        ? Rect.fromLTRB(
            place.right - breadth,
            place.top - _room,
            place.right,
            place.bottom + _room + _symbol + _room,
          )
        : Rect.fromCenter(
            center: place.center,
            width: place.width.clamp(0.0, _longest).toDouble(),
            height: breadth,
          );
    final symbol = Icon(
      facts.icon,
      size: _symbol,
      color: ShellMediaColors.lightForeground,
    );
    final bar = _LevelBar(
      level: facts.level,
      upright: upright,
      color: facts.muted
          ? ShellMediaColors.lightForegroundTertiary
          : ShellTheme.of(context).accent,
    );
    return Stack(
      children: [
        Positioned.fromRect(
          rect: back.translate(
            upright ? (1 - facts.shown) * (breadth + _room) : 0,
            0,
          ),
          child: Opacity(
            opacity: facts.shown,
            child: DecoratedBox(
              decoration: BoxDecoration(
                color: ShellMediaColors.darkSurface.withValues(alpha: 0.78),
                borderRadius: BorderRadius.circular(breadth / 2),
              ),
              child: Padding(
                padding: const EdgeInsets.all(_room),
                child: Flex(
                  direction: upright ? Axis.vertical : Axis.horizontal,
                  children: upright
                      ? [
                          Expanded(child: bar),
                          const SizedBox(height: _room),
                          symbol,
                        ]
                      : [
                          symbol,
                          const SizedBox(width: _room),
                          Expanded(child: bar),
                          const SizedBox(width: _room / 2),
                        ],
                ),
              ),
            ),
          ),
        ),
      ],
    );
  }
}

class _LevelBar extends StatelessWidget {
  const _LevelBar({
    required this.level,
    required this.upright,
    required this.color,
  });

  final double level;
  final bool upright;
  final Color color;

  @override
  Widget build(BuildContext context) => Center(
    child: SizedBox(
      width: upright ? SlimLevel._thickness : null,
      height: upright ? null : SlimLevel._thickness,
      child: ClipRRect(
        borderRadius: BorderRadius.circular(SlimLevel._thickness / 2),
        child: Stack(
          fit: StackFit.expand,
          children: [
            const ColoredBox(color: ShellMediaColors.lightOutline),
            FractionallySizedBox(
              alignment: upright
                  ? Alignment.bottomCenter
                  : Alignment.centerLeft,
              widthFactor: upright ? 1 : level,
              heightFactor: upright ? level : 1,
              child: ColoredBox(color: color),
            ),
          ],
        ),
      ),
    ),
  );
}
