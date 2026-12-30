import 'dart:async';

import 'package:denial_flutter_sdk/effects.dart';
import 'package:denial_flutter_sdk/input.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/system_services.dart';
import 'package:denial_flutter_sdk/theme.dart';
import 'package:flutter/scheduler.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart' show Icons;

import '../../state/reference_shell_controller.dart';
import '../../state/status_bar_height.dart';

/// With rotation locked, a small button when the phone is held another way.
/// One tap turns the screen, and the lock stays on in its new position.
///
/// It stands upright at the bottom right as the phone is held, for a few
/// seconds, and leaves with a turn back, another app or the lock screen.
class MobileRotateButton extends ConsumerStatefulWidget {
  const MobileRotateButton({super.key});

  @override
  ConsumerState<MobileRotateButton> createState() => _MobileRotateButtonState();
}

class _MobileRotateButtonState extends ConsumerState<MobileRotateButton>
    with SingleTickerProviderStateMixin {
  static const _shownFor = Duration(seconds: 5);
  static const _size = 52.0;

  late final _controller = MotionController(
    vsync: this,
    duration: Motion.scaled(const Duration(milliseconds: 170)),
    reverseDuration: Motion.scaled(const Duration(milliseconds: 120)),
  );
  late final _fade = CurvedAnimation(
    parent: _controller,
    curve: Curves.easeOutCubic,
    reverseCurve: Curves.easeInCubic,
  );
  late final StreamSubscription<int> _offers;
  Timer? _timer;

  /// The turn on offer, kept while the button fades out.
  int _turns = 0;
  bool _visible = false;

  @override
  void initState() {
    super.initState();
    _controller.addStatusListener((status) {
      if (status == AnimationStatus.dismissed && mounted) setState(() {});
    });
    _offers = ref.read(denialBridgeProvider).rotationOffers.listen(_onOffer);
  }

  @override
  void dispose() {
    _timer?.cancel();
    unawaited(_offers.cancel());
    _fade.dispose();
    _controller.dispose();
    super.dispose();
  }

  void _onOffer(int turns) {
    if (turns == 0 || ref.read(referenceShellProvider).lockLayerVisible) {
      _hide();
      return;
    }
    _timer?.cancel();
    _timer = Timer(_shownFor, _hide);
    setState(() {
      _turns = turns;
      _visible = true;
    });
    _controller.forward();
  }

  void _hide() {
    _timer?.cancel();
    _timer = null;
    if (!_visible) return;
    setState(() => _visible = false);
    _controller.reverse();
  }

  /// The button leaves at once and the screen turns when a frame without it
  /// is out: the picture that turns has no button in it, and no fade of the
  /// button holds the turn back.
  Future<void> _accept() async {
    final bridge = ref.read(denialBridgeProvider);
    final turns = _turns;
    ref.read(hapticsServiceProvider).tick();
    _timer?.cancel();
    _timer = null;
    _controller.value = 0;
    setState(() => _visible = false);
    await SchedulerBinding.instance.endOfFrame;
    await SchedulerBinding.instance.endOfFrame;
    bridge.acceptRotationOffer(turns);
  }

  @override
  Widget build(BuildContext context) {
    ref.listen(
      referenceShellProvider.select(
        (state) => (state.lockLayerVisible, state.inputWindow?.windowId),
      ),
      (_, _) => _hide(),
    );
    if (!_visible && _controller.isDismissed) return const SizedBox.shrink();
    final theme = context.shellTheme;
    final colors = context.shellColors;
    final radius = BorderRadius.circular(_size / 2);
    final padding = MediaQuery.viewPaddingOf(context);
    return Positioned.fill(
      child: Padding(
        // Clear of the status bar and the gesture pills, which stay where
        // the locked screen has them.
        padding: EdgeInsets.fromLTRB(
          20,
          padding.top + statusBarHeightOf(context, ref),
          20,
          48,
        ),
        child: Align(
          // The device turned one quarter clockwise has its bottom right at
          // the screen's top right.
          alignment: switch (_turns) {
            1 => Alignment.topRight,
            2 => Alignment.topLeft,
            _ => Alignment.bottomLeft,
          },
          child: IgnorePointer(
            ignoring: !_visible,
            child: ShellInputRegion(
              debugLabel: 'Rotate button',
              active: _visible,
              keepEditorFocus: true,
              child: Semantics(
                button: true,
                label: context.l10n.rotateScreen,
                child: GestureDetector(
                  behavior: HitTestBehavior.opaque,
                  onTap: _accept,
                  child: ShellBackdropBlur(
                    separateChild: true,
                    blur: theme.effectivePanelOpacity < 1.0,
                    opacity: _fade,
                    borderRadius: radius,
                    child: DecoratedBox(
                      decoration: BoxDecoration(
                        borderRadius: radius,
                        border:
                            theme.transparencyMode ==
                                ShellTransparencyMode.glass
                            ? null
                            : Border.all(color: colors.hairline),
                        color: theme.panelColor(colors.panelBackground),
                      ),
                      child: SizedBox.square(
                        dimension: _size,
                        child: RotatedBox(
                          quarterTurns: 4 - _turns,
                          child: Icon(
                            Icons.screen_rotation_rounded,
                            size: 24,
                            color: colors.panelText,
                          ),
                        ),
                      ),
                    ),
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}
