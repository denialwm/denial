import 'dart:async';
import 'dart:math' as math;

import 'package:denial_flutter_sdk/effects.dart';
import 'package:denial_flutter_sdk/input.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/platform.dart';
import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/system_services.dart';
import 'package:denial_flutter_sdk/theme.dart';
import 'package:flutter/foundation.dart' show ValueListenable;
import 'package:flutter/gestures.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart' show Icons;

import '../../state/osk_shape.dart';
import '../../state/reference_shell_controller.dart';
import '../../state/reference_shell_metrics.dart';
import '../../state/status_bar_height.dart';
import '../../widgets/lock/lock_screen_layer.dart'
    show userVerificationVisibleProvider;
import '../../widgets/shade/shade_progress.dart' show shadeProgressProvider;
import '../setup/first_user_account.dart' show firstUserHelperProvider;

/// Whether the mobile selection action pill is currently shown over the scene.
///
/// Watched by the OSK suggestion strip so the clipboard paste chip does not
/// compete with the selection pill while both would be visible at once.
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
/// X11 `PRIMARY`, or Flutter's text input). Anchors right above (or below) the
/// selected text whenever Flutter's `EditableTextState` or Wayland's
/// `text-input-v3` cursor rectangle gives us its coordinates, and falls back to
/// riding above the on-screen keyboard or bottom gesture bar when a client only
/// exposes primary selection without geometry. Tapping anywhere outside closes
/// the pill; dragging a Flutter selection handle hides it while dragging and
/// reopens it over the updated selection on release.
class MobileSelectionOverlayLayer extends ConsumerStatefulWidget {
  const MobileSelectionOverlayLayer({super.key});

  @override
  ConsumerState<MobileSelectionOverlayLayer> createState() =>
      _MobileSelectionOverlayLayerState();
}

class _MobileSelectionOverlayLayerState
    extends ConsumerState<MobileSelectionOverlayLayer>
    with SingleTickerProviderStateMixin {
  static const double _horizontalMargin = 16.0;
  static const double _bottomClearance = 40.0;
  static const double _keyboardGap = 12.0;
  static const double _aboveSelectionGap = 16.0;
  static const double _belowSelectionGap = 32.0;
  static const double _enterTravel = 8.0;

  late final AnimationController _controller;
  late final Animation<double> _fade;
  late final Animation<double> _slide;
  late final Animation<double> _shadeProgress;
  late final ValueListenable<double> _edgePanelDrag;
  late final ValueListenable<double> _edgePanelViewportScroll;
  late final Listenable _viewportMotion;
  StreamSubscription<DenialTextInputState>? _subscription;
  DenialTextInputState? _textInput;
  TextEditingController? _attachedEditableController;
  int _dismissedSerial = 0;
  bool _shadeActive = false;
  bool _targetVisible = false;
  bool _mountedPill = false;

  // Tracks a pointer pressed outside the pill while a Flutter selection was
  // active: if the user drags a selection pin so the selection changes before
  // lifting their finger, reopen the pill over the updated range.
  bool _watchingHandleDrag = false;
  TextSelection? _selectionAtOutsidePress;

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
    final shellController = ref.read(referenceShellProvider.notifier);
    _edgePanelDrag = shellController.edgePanelDrag;
    _edgePanelViewportScroll = shellController.edgePanelViewportScroll;
    _viewportMotion = Listenable.merge([
      _edgePanelDrag,
      _edgePanelViewportScroll,
    ]);
    FocusManager.instance.addListener(_onFocusChanged);
    _syncAttachedEditableController();
    final bridge = ref.read(denialBridgeProvider);
    _textInput = bridge.currentTextInputState;
    _subscription = bridge.textInputStates.listen(_onTextInputState);
  }

  @override
  void dispose() {
    _stopWatchingHandleDrag();
    FocusManager.instance.removeListener(_onFocusChanged);
    _attachedEditableController?.removeListener(_onEditableControllerChanged);
    _attachedEditableController = null;
    _shadeProgress.removeListener(_onShadeProgress);
    unawaited(_subscription?.cancel());
    _subscription = null;
    _controller
      ..removeListener(_onAnimationTick)
      ..dispose();
    super.dispose();
  }

  void _startWatchingHandleDrag(TextSelection? initialSelection) {
    _selectionAtOutsidePress = initialSelection;
    if (_watchingHandleDrag) {
      return;
    }
    _watchingHandleDrag = true;
    GestureBinding.instance.pointerRouter.addGlobalRoute(_handleDragRelease);
  }

  void _stopWatchingHandleDrag() {
    _selectionAtOutsidePress = null;
    if (!_watchingHandleDrag) {
      return;
    }
    _watchingHandleDrag = false;
    GestureBinding.instance.pointerRouter.removeGlobalRoute(_handleDragRelease);
  }

  void _handleDragRelease(PointerEvent event) {
    if (event is! PointerUpEvent && event is! PointerCancelEvent) {
      return;
    }
    final initial = _selectionAtOutsidePress;
    _stopWatchingHandleDrag();
    if (!mounted || initial == null) {
      return;
    }
    final editable = _focusedEditableState();
    if (editable == null || editable.widget.obscureText) {
      return;
    }
    final current = editable.textEditingValue.selection;
    if (!current.isCollapsed &&
        current != initial &&
        (_textInput?.selectionSerial ?? 0) != 0) {
      setState(() {
        _dismissedSerial = 0;
      });
    }
  }

  EditableTextState? _focusedEditableState() {
    final editable = FocusManager.instance.primaryFocus?.context
        ?.findAncestorStateOfType<EditableTextState>();
    if (editable == null || !editable.mounted) {
      return null;
    }
    return editable;
  }

  void _syncAttachedEditableController() {
    final next = _focusedEditableState()?.widget.controller;
    if (identical(next, _attachedEditableController)) {
      return;
    }
    _attachedEditableController?.removeListener(_onEditableControllerChanged);
    _attachedEditableController = next;
    _attachedEditableController?.addListener(_onEditableControllerChanged);
  }

  void _onFocusChanged() {
    _syncAttachedEditableController();
    if (_mountedPill && mounted) {
      setState(() {});
    }
  }

  void _onEditableControllerChanged() {
    if ((_mountedPill || (_textInput?.selectionSerial ?? 0) != 0) && mounted) {
      setState(() {});
    }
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
        previous?.selectionEditable != next.selectionEditable ||
        previous?.selectionRect != next.selectionRect;
    _textInput = next;
    _syncAttachedEditableController();
    if (next.selectionSerial == 0) {
      _dismissedSerial = 0;
      _stopWatchingHandleDrag();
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

  void _handleOutsidePress(int serial) {
    final editable = _focusedEditableState();
    final selection =
        editable != null &&
            !editable.widget.obscureText &&
            !editable.textEditingValue.selection.isCollapsed
        ? editable.textEditingValue.selection
        : null;
    if (selection != null) {
      _startWatchingHandleDrag(selection);
    }
    _dismiss(serial);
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

  Rect? _resolveAnchorRect({
    required RenderBox? overlayBox,
    required Size viewSize,
    required double keyboardPan,
    required bool primaryWindowHandlesKeyboard,
    required DenialTextInputState? input,
  }) {
    final editable = _focusedEditableState();
    final safeOverlayBox =
        overlayBox != null && overlayBox.attached && overlayBox.hasSize
        ? overlayBox
        : null;
    if (editable != null &&
        !editable.widget.obscureText &&
        !editable.textEditingValue.selection.isCollapsed &&
        editable.renderEditable.attached &&
        editable.renderEditable.hasSize) {
      final anchors = editable.contextMenuAnchors;
      final primary = safeOverlayBox != null
          ? safeOverlayBox.globalToLocal(anchors.primaryAnchor)
          : anchors.primaryAnchor;
      final secondaryGlobal = anchors.secondaryAnchor;
      final secondary = secondaryGlobal != null
          ? (safeOverlayBox != null
                ? safeOverlayBox.globalToLocal(secondaryGlobal)
                : secondaryGlobal)
          : null;
      final top = primary.dy;
      final bottom = secondary != null && secondary.dy >= top
          ? secondary.dy
          : top + 32.0;
      final centerX = primary.dx;
      if (centerX.isFinite && top.isFinite && bottom.isFinite) {
        return Rect.fromLTRB(centerX, top, centerX, bottom);
      }
    }

    final remoteRect = input?.selectionRect;
    if (remoteRect != null && remoteRect.width >= 0 && remoteRect.height > 0) {
      final panY = primaryWindowHandlesKeyboard ? 0.0 : -keyboardPan;
      final topLeftGlobal = Offset(remoteRect.x, remoteRect.y + panY);
      final bottomRightGlobal = Offset(
        remoteRect.x + remoteRect.width,
        remoteRect.y + remoteRect.height + panY,
      );
      final topLeft = safeOverlayBox != null
          ? safeOverlayBox.globalToLocal(topLeftGlobal)
          : topLeftGlobal;
      final bottomRight = safeOverlayBox != null
          ? safeOverlayBox.globalToLocal(bottomRightGlobal)
          : bottomRightGlobal;
      final local = Rect.fromPoints(topLeft, bottomRight);
      if (local.left.isFinite &&
          local.top.isFinite &&
          local.right.isFinite &&
          local.bottom.isFinite &&
          local.bottom >= 0 &&
          local.top <= viewSize.height &&
          local.right >= 0 &&
          local.left <= viewSize.width) {
        return local;
      }
    }

    return null;
  }

  @override
  Widget build(BuildContext context) {
    final shell = ref.watch(
      referenceShellProvider.select(
        (state) => (
          suppressed:
              state.lockLayerVisible ||
              state.overviewVisible ||
              state.quickSettingsEngaged ||
              state.quickSettingsDragActive ||
              state.launchTransitionActive ||
              state.systemOverlay != null,
          edgePanelVisible: state.edgePanelVisible,
          oskShortcuts: state.oskShortcuts,
          primaryWindowHandlesKeyboard: state.primaryWindowHandlesKeyboard,
        ),
      ),
    );
    final suppressed =
        _shadeActive ||
        shell.suppressed ||
        ref.watch(firstUserHelperProvider) != null ||
        ref.watch(userVerificationVisibleProvider);
    final shape = ref.watch(oskShapeProvider);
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
    final viewPadding = MediaQuery.viewPaddingOf(context);
    final topSafe = viewPadding.top + statusBarHeightOf(context, ref) + 10;

    return Positioned.fill(
      child: LayoutBuilder(
        builder: (layoutContext, constraints) {
          final viewSize = constraints.biggest;
          final panelHeight = ReferenceShellMetrics.edgePanelHeight(
            viewSize,
            shortcuts: shell.oskShortcuts,
            shape: shape,
          );
          final overlayBox = layoutContext.findRenderObject() as RenderBox?;
          return ListenableBuilder(
            listenable: _viewportMotion,
            builder: (context, child) {
              final keyboardProgress = shell.edgePanelVisible
                  ? 1.0
                  : _edgePanelDrag.value;
              final keyboardHeight = panelHeight * keyboardProgress;
              final keyboardPan = _edgePanelViewportScroll.value.clamp(
                0.0,
                keyboardHeight,
              );
              final bottomSafe =
                  viewSize.height -
                  math.max(_bottomClearance, keyboardHeight + _keyboardGap);
              final anchorRect = _resolveAnchorRect(
                overlayBox: overlayBox,
                viewSize: viewSize,
                keyboardPan: keyboardPan,
                primaryWindowHandlesKeyboard:
                    shell.primaryWindowHandlesKeyboard,
                input: input,
              );
              return CustomSingleChildLayout(
                delegate: _SelectionOverlayLayoutDelegate(
                  anchorRect: anchorRect,
                  topSafe: topSafe,
                  bottomSafe: bottomSafe,
                  horizontalMargin: _horizontalMargin,
                  aboveGap: _aboveSelectionGap,
                  belowGap: _belowSelectionGap,
                ),
                child: child,
              );
            },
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
                  child: ShellOutsidePressScope(
                    debugLabel: 'Mobile selection overlay',
                    active: visible,
                    onOutsidePress: () => _handleOutsidePress(serial),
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
                        ),
                      ),
                    ),
                  ),
                ),
              ),
            ),
          );
        },
      ),
    );
  }
}

class _SelectionOverlayLayoutDelegate extends SingleChildLayoutDelegate {
  const _SelectionOverlayLayoutDelegate({
    required this.anchorRect,
    required this.topSafe,
    required this.bottomSafe,
    required this.horizontalMargin,
    required this.aboveGap,
    required this.belowGap,
  });

  final Rect? anchorRect;
  final double topSafe;
  final double bottomSafe;
  final double horizontalMargin;
  final double aboveGap;
  final double belowGap;

  @override
  BoxConstraints getConstraintsForChild(BoxConstraints constraints) {
    final maxWidth = math.max(0.0, constraints.maxWidth - horizontalMargin * 2);
    return BoxConstraints(maxWidth: maxWidth, maxHeight: constraints.maxHeight);
  }

  @override
  Offset getPositionForChild(Size size, Size childSize) {
    final maxX = math.max(
      horizontalMargin,
      size.width - horizontalMargin - childSize.width,
    );
    final minY = topSafe;
    final maxY = math.max(minY, bottomSafe - childSize.height);
    final anchor = anchorRect;
    if (anchor == null) {
      final centeredX = ((size.width - childSize.width) / 2).clamp(
        horizontalMargin,
        maxX,
      );
      return Offset(centeredX, maxY);
    }

    final x = (anchor.center.dx - childSize.width / 2).clamp(
      horizontalMargin,
      maxX,
    );
    final aboveY = anchor.top - aboveGap - childSize.height;
    final belowY = anchor.bottom + belowGap;
    final double y;
    if (aboveY >= minY && aboveY <= maxY) {
      y = aboveY;
    } else if (belowY >= minY && belowY <= maxY) {
      y = belowY;
    } else {
      y = aboveY.clamp(minY, maxY);
    }
    return Offset(x, y);
  }

  @override
  bool shouldRelayout(covariant _SelectionOverlayLayoutDelegate oldDelegate) {
    return anchorRect != oldDelegate.anchorRect ||
        topSafe != oldDelegate.topSafe ||
        bottomSafe != oldDelegate.bottomSafe ||
        horizontalMargin != oldDelegate.horizontalMargin ||
        aboveGap != oldDelegate.aboveGap ||
        belowGap != oldDelegate.belowGap;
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
    required this.onCopy,
    required this.onCut,
    required this.onPaste,
    required this.onSelectAll,
  });

  final Animation<double> fade;
  final bool editable;
  final bool canPaste;
  final String copyLabel;
  final String cutLabel;
  final String pasteLabel;
  final String selectAllLabel;
  final VoidCallback onCopy;
  final VoidCallback onCut;
  final VoidCallback onPaste;
  final VoidCallback onSelectAll;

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
