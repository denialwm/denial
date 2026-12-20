import 'package:flutter/widgets.dart';

import 'package:denial_flutter_sdk/rendering.dart' show BackdropSampler;
import 'package:denial_flutter_sdk/motion.dart';

/// The ink of a mark over what Denial composites behind it, the windows and
/// the wallpaper below it, never the mark itself (`BackdropSampler`): light
/// over a dark backdrop, dark over a bright one. Its area is sampled in
/// [columns] by [rows] cells and the worst cell under [part] sets the ink,
/// which eases from one to the other. It is [fallback] until a sample comes,
/// and where nothing lies behind.
///
/// A mark that moves keeps its sampler's area still around where it travels
/// and passes where it is now as [part]: an area that moves is sampled again
/// on every frame.
class SampledInk extends StatefulWidget {
  const SampledInk({
    required this.fallback,
    required this.builder,
    this.columns = 1,
    this.rows = 1,
    this.part,
    this.child,
    super.key,
  });

  /// The pills' inks.
  static const Color light = Color(0xeef4f4f6);
  static const Color dark = Color(0xdf1b1b21);

  /// The theme's colour for the mark.
  final Color fallback;

  /// Builds the mark in its ink.
  final ValueWidgetBuilder<Color> builder;

  final int columns;
  final int rows;

  /// Where the mark lies in the area, 0 to 1 on each axis; the whole area
  /// when null.
  final Rect? part;

  final Widget? child;

  @override
  State<SampledInk> createState() => _SampledInkState();
}

class _SampledInkState extends State<SampledInk> {
  /// The ink picked last, so a backdrop near the middle keeps it.
  Color? _ink;

  @override
  Widget build(BuildContext context) {
    return BackdropSampler(
      columns: widget.columns,
      rows: widget.rows,
      child: widget.child,
      builder: (context, sample, child) {
        final ink = sample?.inkFor(
          fraction: widget.part ?? const Rect.fromLTWH(0, 0, 1, 1),
          light: SampledInk.light,
          dark: SampledInk.dark,
          current: _ink,
        );
        _ink = ink;
        // The tween needs a colour to end on: the theme's without a sample.
        return TweenAnimationBuilder<Color?>(
          tween: ColorTween(end: ink ?? widget.fallback),
          duration: Motion.scaled(const Duration(milliseconds: 220)),
          curve: Curves.easeOut,
          child: child,
          builder: (context, ink, child) =>
              widget.builder(context, ink!, child),
        );
      },
    );
  }
}
