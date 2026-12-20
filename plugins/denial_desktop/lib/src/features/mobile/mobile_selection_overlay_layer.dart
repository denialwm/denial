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

/// System-wide copy/paste action pill on the mobile shell.
///
/// Appears when the focused shell field or Wayland/XWayland client exposes a
/// non-sensitive text selection (from `text-input-v3`, `primary-selection-v1`,
/// X11 `PRIMARY`, or Flutter's text input). Rides cleanly above the on-screen
/// keyboard when open, or above the bottom gesture bar when closed, and keeps
/// editor focus intact when tapped.
class MobileSelectionOverlayLayer extends ConsumerStatefulWidget {
  const MobileSelectionOverlayLayer({super.key});

  @override
  ConsumerState<MobileSelectionOverlayLayer> createState() =>
      _MobileSelectionOverlayLayerState();
}

class _MobileSelectionOverlayLayerState
    extends ConsumerState<MobileSelectionOverlayLayer> {
  static const double _bottomClearance = 36.0;
  static const double _keyboardGap = 10.0;
  static const Duration _fadeDuration = Duration(milliseconds: 160);

  StreamSubscription<DenialTextInputState>? _subscription;
  DenialTextInputState? _textInput;
  int _dismissedSerial = 0;

  @override
  void initState() {
    super.initState();
    final bridge = ref.read(denialBridgeProvider);
    _textInput = bridge.currentTextInputState;
    _subscription = bridge.textInputStates.listen(_onTextInputState);
  }

  @override
  void dispose() {
    unawaited(_subscription?.cancel());
    _subscription = null;
    super.dispose();
  }

  void _onTextInputState(DenialTextInputState next) {
    final previous = _textInput;
    final serialChanged =
        previous?.selectionSerial != next.selectionSerial ||
        previous?.selectionEditable != next.selectionEditable;
    _textInput = next;
    if (next.selectionSerial == 0) {
      _dismissedSerial = 0;
    }
    if (serialChanged && mounted) {
      setState(() {});
    }
  }

  void _dismiss(int serial) {
    if (serial == 0 || _dismissedSerial == serial) return;
    setState(() {
      _dismissedSerial = serial;
    });
  }

  @override
  Widget build(BuildContext context) {
    final suppressed = ref.watch(
      referenceShellProvider.select(
        (state) =>
            state.lockLayerVisible ||
            state.overviewVisible ||
            state.quickSettingsEngaged ||
            state.launchTransitionActive ||
            state.systemOverlay != null,
      ),
    );
    final clipboard = ref.watch(clipboardHistoryProvider);
    final snapshot = clipboard.snapshot;
    final canPaste =
        snapshot != null && !snapshot.locked && snapshot.entries.isNotEmpty;

    final input = _textInput;
    final serial = input?.selectionSerial ?? 0;
    final editable = input?.selectionEditable ?? false;
    final visible = !suppressed && serial != 0 && serial != _dismissedSerial;

    final bridge = ref.read(denialBridgeProvider);
    final haptics = ref.read(hapticsServiceProvider);
    final l10n = context.l10n;

    return Positioned(
      left: 12,
      right: 12,
      bottom: _bottomClearance,
      child: KeyboardRide(
        clearance: _bottomClearance,
        gap: _keyboardGap,
        child: Center(
          child: IgnorePointer(
            ignoring: !visible,
            child: ExcludeSemantics(
              excluding: !visible,
              child: AnimatedOpacity(
                opacity: visible ? 1.0 : 0.0,
                duration: _fadeDuration,
                child: AnimatedScale(
                  scale: visible ? 1.0 : 0.94,
                  duration: _fadeDuration,
                  curve: Curves.easeOutCubic,
                  child: TextFieldTapRegion(
                    child: ShellInputRegion(
                      debugLabel: 'Mobile selection overlay',
                      active: visible,
                      keepEditorFocus: true,
                      child: _SelectionOverlayPill(
                        blurActive: visible,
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
      ),
    );
  }
}

class _SelectionOverlayPill extends StatelessWidget {
  const _SelectionOverlayPill({
    required this.blurActive,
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

  final bool blurActive;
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

  static const BorderRadius _radius = BorderRadius.all(Radius.circular(24));

  @override
  Widget build(BuildContext context) {
    final shellTheme = ShellTheme.of(context);
    final colors = context.shellColors;
    final accent = shellTheme.accentPalette;

    final divider = SizedBox(
      width: 1,
      height: 20,
      child: ColoredBox(color: colors.hairline),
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
      child: ShellBackdropBlur(
        separateChild: true,
        blur: blurActive && shellTheme.effectivePanelOpacity < 1.0,
        borderRadius: _radius,
        child: DecoratedBox(
          decoration: BoxDecoration(
            borderRadius: _radius,
            border: Border.all(color: accent.outline),
            color: shellTheme.panelColor(
              Color.alphaBlend(
                accent.primary.withValues(alpha: 0.10),
                colors.surfaceContainerLow,
              ),
            ),
            boxShadow: [
              BoxShadow(
                color: colors.shadow.withValues(alpha: 0.24),
                blurRadius: 16,
                offset: const Offset(0, 6),
              ),
            ],
          ),
          child: SingleChildScrollView(
            scrollDirection: Axis.horizontal,
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: 4, vertical: 3),
              child: Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  for (var index = 0; index < buttons.length; index++) ...[
                    if (index > 0) divider,
                    buttons[index],
                  ],
                  divider,
                  Semantics(
                    button: true,
                    label: dismissLabel,
                    child: GestureDetector(
                      behavior: HitTestBehavior.opaque,
                      onTap: onDismiss,
                      child: Padding(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 10,
                          vertical: 10,
                        ),
                        child: Icon(
                          Icons.close_rounded,
                          size: 18,
                          color: colors.textSecondary,
                        ),
                      ),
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

class _OverlayActionButton extends StatelessWidget {
  const _OverlayActionButton({
    required this.icon,
    required this.label,
    required this.onTap,
  });

  final IconData icon;
  final String label;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final colors = context.shellColors;
    return Semantics(
      button: true,
      label: label,
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTap: onTap,
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Icon(icon, size: 17, color: colors.panelText),
              const SizedBox(width: 6),
              Text(
                label,
                maxLines: 1,
                softWrap: false,
                style: ShellText.cardTitle.copyWith(
                  color: colors.panelText,
                  fontSize: 14,
                  fontWeight: FontWeight.w500,
                  height: 1.0,
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}
