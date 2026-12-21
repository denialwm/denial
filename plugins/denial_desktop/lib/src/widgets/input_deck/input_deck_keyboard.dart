import 'dart:math' as math;

import 'package:denial_flutter_sdk/platform.dart';
import 'package:denial_flutter_sdk/tokens.dart';
import 'package:flutter/widgets.dart';

import '../../state/reference_shell_metrics.dart';
import '../osk/shell_osk_host.dart';
import '../osk/shell_osk_panel.dart';
import 'input_deck_surface.dart';

/// Input-deck keyboard built on [ShellOskHost] in its wide deck presentation.
///
/// Shares glide typing, word suggestions, autocorrect, layouts, language
/// switching, and fcitx5 integration with the slide-in OSK, while using the
/// deck's extra space for a number/function row and desktop side wings.
class InputDeckKeyboard extends StatelessWidget {
  const InputDeckKeyboard({required this.bridge, this.onTyped, super.key});

  final DenialBridge bridge;

  /// Every key that types, but no shortcut.
  final VoidCallback? onTyped;

  static const _padding = 10.0;
  static const _rowGap = 7.0;
  static const _keyGap = 6.0;
  static const _verticalRowUnits = 5.041;

  /// Upper width bound for [height]; wider keyboards stretch keys past
  /// comfortable proportions, so the deck centers a narrower one instead.
  static double maximumWidth(double height) {
    final strip = (height * 0.13)
        .clamp(38.0, ReferenceShellMetrics.oskSuggestionStripHeight)
        .toDouble();
    final innerHeight = math.max(
      0.0,
      height - strip - 2 * _padding - 4 * _rowGap,
    );
    final row = innerHeight / _verticalRowUnits;
    return ShellOskPanel.deckColumns * (row * 1.45 + _keyGap) + 56.0;
  }

  @override
  Widget build(BuildContext context) {
    // Keys sit beside the clipped glass so key popups and accent pickers can
    // rise above the panel's top edge cleanly.
    return Stack(
      fit: StackFit.expand,
      clipBehavior: Clip.none,
      children: [
        const InputDeckGlass(
          radius: ShellRadii.panel,
          child: SizedBox.expand(),
        ),
        RepaintBoundary(
          child: ShellOskHost(
            presentation: ShellOskPresentation.deck,
            bridge: bridge,
            onTyped: onTyped,
          ),
        ),
      ],
    );
  }
}
