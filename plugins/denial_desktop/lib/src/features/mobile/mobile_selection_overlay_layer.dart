import 'dart:async';

import 'package:denial_flutter_sdk/effects.dart';
import 'package:denial_flutter_sdk/input.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/platform.dart';
import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/system_services.dart';
import 'package:denial_flutter_sdk/theme.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart' show Icons;

import '../../state/reference_shell_controller.dart';
import '../../widgets/edge_panel_layer.dart';
import '../../widgets/lock/lock_screen_layer.dart'
    show userVerificationVisibleProvider;
import '../../widgets/shade/shade_progress.dart' show shadeProgressProvider;
import '../setup/first_user_account.dart' show firstUserHelperProvider;

/// Whether the mobile selection action pill is currently shown over the scene.
///
/// Watched by the OSK suggestion strip so the clipboard paste chip does not
/// compete with the selection pill when both would sit adjacent.
final mobileSelectionOverlayVisibleProvider =
    NotifierProvider<_MobileSelectionOverlayVisibleNotifier, bool>(
      _MobileSelectionOverlayVisibleNotifier.new,
    );

class _MobileSelectionOverlayVisibleNotifier extends Notifier<bool> {
  @override
  bool build() => false;

  void setVisible(bool visible) {
    if (state != visible) {
      state = visible;
    }
  }
}

/// System-wide copy/paste action pill on the mobile shell.
///
/// Appears when the focused shell field or Wayland/XWayland client exposes a
/// non-sensitive text selection (from `text-input-v3`, `primary-selection-v1`,
/// X11 `PRIMARY`, or Flutter's text input). Mounted inside the mobile scene
/// below the status-bar shade so pulling down quick settings always covers it,
/// and rides cleanly above the on-screen keyboard when open without stealing
/// editor focus.
class MobileSelectionOverlayLayer extends ConsumerStatefulWidget {
  const MobileSelectionOverlayLayer({super.key});

  @override
  ConsumerState<MobileSelectionOverlayLayer> createState() =>
      _MobileSelectionOverlayLayerState();
}

class _MobileSelectionOverlayLayerState
    extends ConsumerState<MobileSelectionOverlayLayer>
    with SingleTickerProviderStateMixin {
  static const double _bottomClearance = 40.0;
  static const double _keyboardGap = 12.0;
  static const double _enterTravel = 8.0;

  late final AnimationController _controller;
  late final Animation<double> _fade;
  late final Animation<double> _slide;
  late final Animation<double> _shadeProgress;
  StreamSubscription<DenialTextInputState>? _subscription;
  DenialTextInputState? _textInput;
  int _dismissedSerial = 0;
  bool _shadeActive = false;
  bool _targetVisible = false;
  bool _mountedPill = false;

  @override
  void initState() {
    super.initState();
    _controller = MotionController(
      vsync: this,
      duration: Motion.scaled(const Duration(milliseconds: 170)),
      reverseDuration: Motion.scaled(const Duration(milliseconds: 120)),
    )..addListener(_onAnimationTick);
    _fade = CurvedAnimation(
      parent: _controller,
      curve: Curves.easeOutCubic,
      reverseCurve: Curves.easeInCubic,
    );
    _slide = CurvedAnimation(
      parent: _controller,
      curve: Curves.easeOutCubic,
      reverseCurve: Curves.easeInCubic,
    );
    _shadeProgress = ref.read(shadeProgressProvider)
      ..addListener(_onShadeProgress);
    _shadeActive = _shadeProgress.value > 0.01;
    final bridge = ref.read(denialBridgeProvider);
    _textInput = bridge.currentTextInputState;
    _subscription = bridge.textInputStates.listen(_onTextInputState);
  }

  @override
  void dispose() {
    _shadeProgress.removeListener(_onShadeProgress);
    unawaited(_subscription?.cancel());
    _subscription = null;
    _controller
      ..removeListener(_onAnimationTick)
      ..dispose();
    super.dispose();
  }

  void _onAnimationTick() {
    final shouldMount = _targetVisible || _controller.value > 0.001;
    if (shouldMount != _mountedPill && mounted) {
      setState(() {
        _mountedPill = shouldMount;
      });
    }
  }

  void _onShadeProgress() {
    final active = _shadeProgress.value > 0.01;
    if (active == _shadeActive) return;
    _shadeActive = active;
    if (mounted) {
      setState(() {});
    }
  }

  void _onTextInputState(DenialTextInputState next) {
    final previous = _textInput;
    final changed =
        previous?.selectionSerial != next.selectionSerial ||
        previous?.selectionEditable != next.selectionEditable;
    _textInput = next;
    if (next.selectionSerial == 0) {
      _dismissedSerial = 0;
    }
    if (changed && mounted) {
      setState(() {});
    }
  }

  void _dismiss(int serial) {
    if (serial == 0 || _dismissedSerial == serial) return;
    setState(() {
      _dismissedSerial = serial;
    });
  }

  void _syncVisibility(bool visible, {required bool disableAnimations}) {
    if (visible == _targetVisible) return;
    _targetVisible = visible;
    final notifier = ref.read(mobileSelectionOverlayVisibleProvider.notifier);
    Future<void>.microtask(() {
      if (mounted) {
        notifier.setVisible(_targetVisible);
      }
    });
    if (visible && !_mountedPill) {
      _mountedPill = true;
    }
    if (disableAnimations) {
      _controller.value = visible ? 1.0 : 0.0;
      _mountedPill = visible;
      return;
    }
    if (visible) {
      unawaited(_controller.forward());
    } else {
      unawaited(_controller.reverse());
    }
  }

  @override
  Widget build(BuildContext context) {
    final suppressed =
        _shadeActive ||
        ref.watch(
          referenceShellProvider.select(
            (state) =>
                state.lockLayerVisible ||
                state.overviewVisible ||
                state.quickSettingsEngaged ||
                state.quickSettingsDragActive ||
                state.launchTransitionActive ||
                state.systemOverlay != null,
          ),
        ) ||
        ref.watch(firstUserHelperProvider) != null ||
        ref.watch(userVerificationVisibleProvider);
    final clipboard = ref.watch(clipboardHistoryProvider);
    final snapshot = clipboard.snapshot;
    final canPaste =
        snapshot != null && !snapshot.locked && snapshot.entries.isNotEmpty;

    final input = _textInput;
    final serial = input?.selectionSerial ?? 0;
    final editable = input?.selectionEditable ?? false;
    final visible = !suppressed && serial != 0 && serial != _dismissedSerial;

    _syncVisibility(
      visible,
      disableAnimations: MediaQuery.disableAnimationsOf(context),
    );

    if (!_mountedPill) {
      return const SizedBox.shrink();
    }

    final bridge = ref.read(denialBridgeProvider);
    final haptics = ref.read(hapticsServiceProvider);
    final l10n = context.l10n;

    return Positioned(
      left: 16,
      right: 16,
      bottom: _bottomClearance,
      child: KeyboardRide(
        clearance: _bottomClearance,
        gap: _keyboardGap,
        child: Center(
          child: IgnorePointer(
            ignoring: !visible,
            child: ExcludeSemantics(
              excluding: !visible,
              child: AnimatedBuilder(
                animation: _slide,
                builder: (context, child) {
                  final dy = (1.0 - _slide.value) * _enterTravel;
                  return dy == 0.0
                      ? child!
                      : Transform.translate(
                          offset: Offset(0, dy),
                          child: child,
                        );
                },
                child: TextFieldTapRegion(
                  child: ShellInputRegion(
                    debugLabel: 'Mobile selection overlay',
                    active: visible,
                    keepEditorFocus: true,
                    child: _SelectionOverlayPill(
                      fade: _fade,
                      editable: editable,
                      canPaste: canPaste,
                      copyLabel: l10n.selectionActionCopy,
                      cutLabel: l10n.selectionActionCut,
                      pasteLabel: l10n.selectionActionPaste,
                      selectAllLabel: l10n.selectionActionSelectAll,
                      dismissLabel: l10n.selectionActionDismiss,
                      onCopy: () {
                        haptics.tick();
                        bridge.sendKeyboardCopy();
                        _dismiss(serial);
                      },
                      onCut: () {
                        haptics.tick();
                        bridge.sendKeyboardCut();
                        _dismiss(serial);
                      },
                      onPaste: () {
                        haptics.tick();
                        bridge.sendKeyboardPaste();
                        _dismiss(serial);
                      },
                      onSelectAll: () {
                        haptics.tick();
                        bridge.sendKeyboardSelectAll();
                      },
                      onDismiss: () => _dismiss(serial),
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

class _SelectionOverlayPill extends StatelessWidget {
  const _SelectionOverlayPill({
    required this.fade,
    required this.editable,
    required this.canPaste,
    required this.copyLabel,
    required this.cutLabel,
    required this.pasteLabel,
    required this.selectAllLabel,
    required this.dismissLabel,
    required this.onCopy,
    required this.onCut,
    required this.onPaste,
    required this.onSelectAll,
    required this.onDismiss,
  });

  final Animation<double> fade;
  final bool editable;
  final bool canPaste;
  final String copyLabel;
  final String cutLabel;
  final String pasteLabel;
  final String selectAllLabel;
  final String dismissLabel;
  final VoidCallback onCopy;
  final VoidCallback onCut;
  final VoidCallback onPaste;
  final VoidCallback onSelectAll;
  final VoidCallback onDismiss;

  @override
  Widget build(BuildContext context) {
    final shellTheme = ShellTheme.of(context);
    final colors = context.shellColors;
    final radius = BorderRadius.circular(shellTheme.panelRadius);
    final glass = shellTheme.transparencyMode == ShellTransparencyMode.glass;

    final divider = SizedBox(
      width: 1,
      height: 24,
      child: ColoredBox(color: colors.hairlineSoft),
    );

    final buttons = <Widget>[
      if (editable)
        _OverlayActionButton(
          icon: Icons.content_cut_rounded,
          label: cutLabel,
          onTap: onCut,
        ),
      _OverlayActionButton(
        icon: Icons.content_copy_rounded,
        label: copyLabel,
        onTap: onCopy,
      ),
      if (editable && canPaste)
        _OverlayActionButton(
          icon: Icons.content_paste_rounded,
          label: pasteLabel,
          onTap: onPaste,
        ),
      if (editable)
        _OverlayActionButton(
          icon: Icons.select_all_rounded,
          label: selectAllLabel,
          onTap: onSelectAll,
        ),
    ];

    return RepaintBoundary(
      child: AnimatedBuilder(
        animation: fade,
        builder: (context, child) {
          final shadowAlpha = colors.shadowSoft.a * fade.value;
          return DecoratedBox(
            decoration: BoxDecoration(
              borderRadius: radius,
              boxShadow: shadowAlpha <= 0.001
                  ? const []
                  : [
                      BoxShadow(
                        color: colors.shadowSoft.withValues(alpha: shadowAlpha),
                        blurRadius: 24,
                        offset: const Offset(0, 8),
                      ),
                    ],
            ),
            child: child,
          );
        },
        child: ShellBackdropBlur(
          separateChild: true,
          blur: shellTheme.effectivePanelOpacity < 1.0,
          opacity: fade,
          borderRadius: radius,
          child: DecoratedBox(
            decoration: BoxDecoration(
              borderRadius: radius,
              border: glass ? null : Border.all(color: colors.hairline),
              color: shellTheme.panelColor(colors.panelBackground),
            ),
            child: SingleChildScrollView(
              scrollDirection: Axis.horizontal,
              child: Padding(
                padding: const EdgeInsets.all(6),
                child: Row(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    for (var index = 0; index < buttons.length; index++) ...[
                      if (index > 0) divider,
                      buttons[index],
                    ],
                    divider,
                    _OverlayDismissButton(
                      label: dismissLabel,
                      onTap: onDismiss,
                    ),
                  ],
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _OverlayActionButton extends StatefulWidget {
  const _OverlayActionButton({
    required this.icon,
    required this.label,
    required this.onTap,
  });

  final IconData icon;
  final String label;
  final VoidCallback onTap;

  @override
  State<_OverlayActionButton> createState() => _OverlayActionButtonState();
}

class _OverlayActionButtonState extends State<_OverlayActionButton> {
  bool _pressed = false;

  void _setPressed(bool pressed) {
    if (_pressed != pressed) {
      setState(() => _pressed = pressed);
    }
  }

  @override
  Widget build(BuildContext context) {
    final theme = ShellTheme.of(context);
    final colors = context.shellColors;
    final buttonRadius = BorderRadius.circular(
      (theme.panelRadius - 6).clamp(10.0, 28.0),
    );
    return Semantics(
      button: true,
      label: widget.label,
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTapDown: (_) => _setPressed(true),
        onTapCancel: () => _setPressed(false),
        onTapUp: (_) => _setPressed(false),
        onTap: widget.onTap,
        child: DecoratedBox(
          decoration: BoxDecoration(
            borderRadius: buttonRadius,
            color: _pressed ? colors.panelHighlight : null,
          ),
          child: ConstrainedBox(
            constraints: const BoxConstraints(minHeight: 48),
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 12),
              child: Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  Icon(widget.icon, size: 21, color: colors.panelText),
                  const SizedBox(width: 8),
                  Text(
                    widget.label,
                    maxLines: 1,
                    softWrap: false,
                    style: ShellText.cardTitle.copyWith(
                      color: colors.panelText,
                      fontSize: 18,
                      fontWeight: FontWeight.w500,
                      height: 1.0,
                    ),
                  ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _OverlayDismissButton extends StatefulWidget {
  const _OverlayDismissButton({required this.label, required this.onTap});

  final String label;
  final VoidCallback onTap;

  @override
  State<_OverlayDismissButton> createState() => _OverlayDismissButtonState();
}

class _OverlayDismissButtonState extends State<_OverlayDismissButton> {
  bool _pressed = false;

  void _setPressed(bool pressed) {
    if (_pressed != pressed) {
      setState(() => _pressed = pressed);
    }
  }

  @override
  Widget build(BuildContext context) {
    final theme = ShellTheme.of(context);
    final colors = context.shellColors;
    final buttonRadius = BorderRadius.circular(
      (theme.panelRadius - 6).clamp(10.0, 28.0),
    );
    return Semantics(
      button: true,
      label: widget.label,
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTapDown: (_) => _setPressed(true),
        onTapCancel: () => _setPressed(false),
        onTapUp: (_) => _setPressed(false),
        onTap: widget.onTap,
        child: DecoratedBox(
          decoration: BoxDecoration(
            borderRadius: buttonRadius,
            color: _pressed ? colors.panelHighlight : null,
          ),
          child: SizedBox.square(
            dimension: 48,
            child: Center(
              child: Icon(
                Icons.close_rounded,
                size: 22,
                color: colors.textSecondary,
              ),
            ),
          ),
        ),
      ),
    );
  }
}
