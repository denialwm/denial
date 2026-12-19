import 'package:material_ui/material_ui.dart';

import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/tokens.dart';
import 'package:denial_flutter_sdk/motion.dart';

class PageDots extends StatelessWidget {
  const PageDots({super.key, required this.count, required this.active});

  final int count;
  final int active;

  @override
  Widget build(BuildContext context) {
    if (count <= 1) {
      return const SizedBox(height: 8);
    }

    return Row(
      mainAxisAlignment: MainAxisAlignment.center,
      children: [
        for (var index = 0; index < count; index += 1)
          AnimatedContainer(
            duration: Motion.scaled(const Duration(milliseconds: 180)),
            curve: Curves.easeOutCubic,
            width: index == active ? 20 : 7,
            height: 7,
            margin: const EdgeInsets.symmetric(horizontal: 4),
            decoration: BoxDecoration(
              color: index == active
                  ? ShellMediaColors.lightForeground.withValues(alpha: 0.87)
                  : ShellMediaColors.lightForeground.withValues(alpha: 0.33),
              borderRadius: context.shellTheme.borderRadius(4),
            ),
          ),
      ],
    );
  }
}
