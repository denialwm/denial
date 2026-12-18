import 'dart:math' as math;

import 'package:flutter/widgets.dart';

import 'package:denial_flutter_sdk/rendering.dart';

/// The frosted wallpaper over [overlay], fading in with [opacity]. Without
/// a captured frost, the overlay alone darkens or lightens what is beneath.
class HomeFrost extends StatelessWidget {
  const HomeFrost({super.key, required this.overlay, this.opacity});

  final Color overlay;
  final Animation<double>? opacity;

  @override
  Widget build(BuildContext context) {
    final cache = WindowBackdropCache.maybeOf(context);
    if (cache == null) {
      final fallback = ColoredBox(
        color: overlay.withValues(alpha: math.min(1, overlay.a * 2.4)),
      );
      final fade = opacity;
      return fade == null
          ? fallback
          : FadeTransition(opacity: fade, child: fallback);
    }
    return WindowBackdropCache(
      backdrop: cache.backdrop,
      motion: cache.motion,
      overlayColor: overlay,
      child: Builder(
        builder: (context) => WindowBackdropSlice(
          cache: WindowBackdropCache.maybeOf(context)!,
          opacity: opacity,
          fadeOverlay: true,
        ),
      ),
    );
  }
}
