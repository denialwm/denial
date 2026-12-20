import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/status_bar.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../features/default_shell/panel_composition.dart';
import 'status_glyphs.dart';

/// The marks plugins put in the status bar ([ShellStatusMark]), in the
/// composition's order, each followed by the gap between status groups.
/// Nothing while none shows.
class PluginStatusMarks extends ConsumerWidget {
  const PluginStatusMarks({
    super.key,
    this.color,
    this.scale = 1,
    this.lockScreen = false,
  });

  final Color? color;
  final double scale;

  /// Leaves private marks out.
  final bool lockScreen;

  /// Material symbols draw in 20 of their 24 units: at this size their drawn
  /// part is as tall as the built-in marks.
  static const double _symbolScale = 24 / 20;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final marks = ref.watch(statusMarksProvider);
    if (marks.isEmpty) return const SizedBox.shrink();
    final metrics = StatusRowMetrics(scale);
    final foreground = color ?? context.shellColors.textPrimary;
    final children = <Widget>[];
    for (final mark in marks) {
      final state = mark.watch(context, ref);
      if (state == null || (lockScreen && state.private)) continue;
      children
        ..add(
          Semantics(
            key: ValueKey(mark.id),
            label: state.label,
            excludeSemantics: true,
            child: SizedBox.square(
              dimension: metrics.iconHeight,
              child: OverflowBox(
                maxWidth: double.infinity,
                maxHeight: double.infinity,
                child: Icon(
                  state.icon,
                  size: metrics.iconHeight * _symbolScale,
                  color: foreground,
                ),
              ),
            ),
          ),
        )
        ..add(SizedBox(width: metrics.groupGap));
    }
    if (children.isEmpty) return const SizedBox.shrink();
    return Row(mainAxisSize: MainAxisSize.min, children: children);
  }
}
