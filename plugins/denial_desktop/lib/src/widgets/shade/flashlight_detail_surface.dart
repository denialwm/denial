import 'package:material_ui/material_ui.dart' show Icons;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/state.dart';

import 'liquid_range_bar.dart';
import 'shade_dialog_motion.dart';

/// Floating vertical torch brightness slider shown when long-pressing the
/// flashlight quick tile. Tapping outside the slider dismisses the popup.
class FlashlightDetailSurface extends ConsumerWidget {
  const FlashlightDetailSurface({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final flashlight = ref.watch(flashlightProvider);
    final controller = ref.read(flashlightProvider.notifier);
    final sliderValue = flashlight.available
        ? (flashlight.on ? flashlight.level : 0.0)
        : null;

    return SafeArea(
      minimum: const EdgeInsets.all(24),
      child: Center(
        child: SizedBox(
          width: 112,
          height: 280,
          child: ShadeDialogBead(
            child: LiquidRangeBar(
              icon: Icons.flashlight_on_rounded,
              iconScale: 1.35,
              value: sliderValue,
              trackColor: context.shellColors.brightnessTrack,
              onChanged: controller.setLevel,
              onChangeEnd: controller.commitLevel,
            ),
          ),
        ),
      ),
    );
  }
}
