import 'package:denial_desktop/src/state/reference_shell_controller.dart';
import 'package:denial_desktop/src/state/reference_shell_metrics.dart';

import 'package:flutter/foundation.dart' show ValueListenable;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/platform.dart';
import 'package:denial_flutter_sdk/models.dart'
    show DenialKeyboardConfiguration;
import 'package:denial_flutter_sdk/settings.dart';
import 'package:denial_flutter_sdk/system_services.dart';
import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';

import 'liquid_pill.dart';
import 'osk/osk_layouts.dart';
import 'osk/shell_osk_panel.dart';
import '../state/input_deck.dart';

import 'package:denial_flutter_sdk/rendering.dart';
import 'package:denial_flutter_sdk/effects.dart';

/// Keeps the software keyboard above applications and shell surfaces,
/// including the compositor-owned lock screen.
class SystemKeyboardLayer extends ConsumerWidget {
  const SystemKeyboardLayer({this.hints = false, super.key});

  /// Shows where the opening swipe starts, and the scroll strip's thumb
  /// while the keyboard is open: the phone's, beside its home pill.
  final bool hints;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final enabled = ref.watch(
      referenceShellProvider.select((state) => !state.launchTransitionActive),
    );
    final deckActive = ref.watch(
      inputDeckProvider.select((deck) => deck.activeOutput != null),
    );
    final showKeyboard =
        enabled &&
        (!deckActive ||
            ref.watch(referenceShellProvider.select((state) => state.locked)));
    return Offstage(
      offstage: !showKeyboard,
      child: TickerMode(
        enabled: showKeyboard,
        child: IgnorePointer(
          ignoring: !showKeyboard,
          child: EdgePanelLayer(hints: hints),
        ),
      ),
    );
  }
}

/// Moves mobile content as the user pans it with the keyboard's right-edge
/// scroll strip. The keyboard slides in over the content, which stays in
/// place until the strip lifts it, at most the keyboard's height.
///
/// The keyboard and its strip must remain stationary, so every full-screen
/// surface that should follow the pan wraps itself in this boundary instead
/// of duplicating the translation.
class MobileKeyboardViewport extends ConsumerStatefulWidget {
  const MobileKeyboardViewport({
    required this.child,
    this.appScene = false,
    super.key,
  });

  final Widget child;

  /// The application scene stays in place while its primary window lays
  /// itself out around the keyboard (denial-insets-v1 keyboard inset).
  final bool appScene;

  @override
  ConsumerState<MobileKeyboardViewport> createState() =>
      _MobileKeyboardViewportState();
}

class _MobileKeyboardViewportState
    extends ConsumerState<MobileKeyboardViewport> {
  final _translation = ValueNotifier(Offset.zero);
  late final ValueListenable<double> _drag;
  late final ValueListenable<double> _scroll;
  double _panelHeight = 0;

  @override
  void initState() {
    super.initState();
    final controller = ref.read(referenceShellProvider.notifier);
    _drag = controller.edgePanelDrag..addListener(_syncTranslation);
    _scroll = controller.edgePanelViewportScroll..addListener(_syncTranslation);
  }

  void _syncTranslation() {
    final state = ref.read(referenceShellProvider);
    final progress = widget.appScene && state.primaryWindowHandlesKeyboard
        ? 0.0
        : (state.edgePanelVisible ? 1.0 : _drag.value);
    final keyboardOffset = _panelHeight * progress;
    _translation.value = Offset(0, -_scroll.value.clamp(0.0, keyboardOffset));
  }

  @override
  void dispose() {
    _drag.removeListener(_syncTranslation);
    _scroll.removeListener(_syncTranslation);
    _translation.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    ref.listen(
      referenceShellProvider.select(
        (state) => (
          state.edgePanelVisible,
          widget.appScene && state.primaryWindowHandlesKeyboard,
        ),
      ),
      (_, _) => _syncTranslation(),
    );
    final shortcuts = ref.watch(
      referenceShellProvider.select((state) => state.oskShortcuts),
    );
    return LayoutBuilder(
      builder: (context, constraints) {
        _panelHeight = ReferenceShellMetrics.edgePanelHeight(
          constraints.biggest,
          shortcuts: shortcuts,
        );
        _syncTranslation();
        return CompositedTranslation(
          translation: _translation,
          devicePixelRatio: MediaQuery.devicePixelRatioOf(context),
          child: widget.child,
        );
      },
    );
  }
}

/// Keeps [child], which sits [clearance] above the view's bottom edge, clear
/// of the keyboard as it slides in: it rides [gap] above the keys while they
/// would cover it, as an app's composer does, and stays put otherwise. Only
/// its layer moves; content around it stays in place.
class KeyboardRide extends ConsumerStatefulWidget {
  const KeyboardRide({
    required this.clearance,
    required this.child,
    this.gap = 12,
    super.key,
  });

  final double clearance;
  final double gap;
  final Widget child;

  @override
  ConsumerState<KeyboardRide> createState() => _KeyboardRideState();
}

class _KeyboardRideState extends ConsumerState<KeyboardRide> {
  final _translation = ValueNotifier(Offset.zero);
  late final ValueListenable<double> _drag;
  double _panelHeight = 0;

  @override
  void initState() {
    super.initState();
    _drag = ref.read(referenceShellProvider.notifier).edgePanelDrag
      ..addListener(_sync);
  }

  void _sync() {
    final state = ref.read(referenceShellProvider);
    final progress = state.edgePanelVisible ? 1.0 : _drag.value;
    final keys = _panelHeight * progress + widget.gap - widget.clearance;
    _translation.value = Offset(0, keys > 0 ? -keys : 0);
  }

  @override
  void dispose() {
    _drag.removeListener(_sync);
    _translation.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    ref.listen(
      referenceShellProvider.select((state) => state.edgePanelVisible),
      (_, _) => _sync(),
    );
    _panelHeight = ReferenceShellMetrics.edgePanelHeight(
      MediaQuery.sizeOf(context),
      shortcuts: ref.watch(
        referenceShellProvider.select((state) => state.oskShortcuts),
      ),
    );
    _sync();
    return CompositedTranslation(
      translation: _translation,
      devicePixelRatio: MediaQuery.devicePixelRatioOf(context),
      child: widget.child,
    );
  }
}

class EdgePanelLayer extends ConsumerStatefulWidget {
  const EdgePanelLayer({this.hints = false, super.key});

  final bool hints;

  @override
  ConsumerState<EdgePanelLayer> createState() => _EdgePanelLayerState();
}

class _EdgePanelLayerState extends ConsumerState<EdgePanelLayer>
    with SingleTickerProviderStateMixin {
  late final AnimationController _controller;
  late final ValueListenable<double> _drag;
  final _translation = ValueNotifier(Offset.zero);
  double _panelHeight = 0;
  bool _shown = false;
  bool _scrollReady = false;

  /// The keyboard height last reported to applications laid out around it.
  int? _reportedHeight;

  @override
  void initState() {
    super.initState();
    final state = ref.read(referenceShellProvider);
    _drag = ref.read(referenceShellProvider.notifier).edgePanelDrag
      ..addListener(_followDrag);
    _controller = AnimationController.unbounded(
      vsync: this,
      value: state.edgePanelVisible ? 1.0 : _drag.value,
    )..addListener(_updatePresentation);
    _shown = unit(_controller.value) > 0.001;
    _scrollReady = unit(_controller.value) >= 0.98;
    ref.read(hapticsServiceProvider).prewarm();
  }

  // The drag moves the keyboard on every frame without touching shell state.
  void _followDrag() {
    if (!ref.read(referenceShellProvider).edgePanelDragActive) return;
    _controller.stop();
    _controller.value = _drag.value;
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _measure();
  }

  /// The view or the shortcut row changed the keyboard's height.
  void _measure() {
    final state = ref.read(referenceShellProvider);
    _panelHeight = ReferenceShellMetrics.edgePanelHeight(
      MediaQuery.sizeOf(context),
      shortcuts: state.oskShortcuts,
    );
    _updateTranslation();
    _reportMotion(state.edgePanelVisible);
  }

  @override
  void dispose() {
    _drag.removeListener(_followDrag);
    _controller.dispose();
    _translation.dispose();
    super.dispose();
  }

  /// Tells applications laid out around the keyboard where it settles and
  /// how long the spring there takes, once per motion. A drag is reported
  /// when it is released.
  void _reportMotion(bool visible) {
    final height = visible ? _panelHeight.round() : 0;
    if (height == _reportedHeight) return;
    _reportedHeight = height;
    ref
        .read(denialBridgeProvider)
        .reportKeyboardPanelMotion(
          height,
          springSettleDuration(
            _controller.value,
            visible ? 1.0 : 0.0,
            extent: _panelHeight,
          ),
        );
  }

  void _updateTranslation() {
    _translation.value = Offset(
      0,
      _panelHeight * (1 - unit(_controller.value)),
    );
  }

  void _updatePresentation() {
    _updateTranslation();
    final progress = unit(_controller.value);
    final shown = progress > 0.001;
    final scrollReady = progress >= 0.98;
    if (_shown == shown && _scrollReady == scrollReady) return;
    setState(() {
      _shown = shown;
      _scrollReady = scrollReady;
    });
  }

  void _onPanelChanged((bool, bool) signal) {
    final (visible, dragActive) = signal;
    if (dragActive) {
      _controller.stop();
      _controller.value = visible ? 1.0 : _drag.value;
    } else {
      _reportMotion(visible);
      springTo(
        _controller,
        visible ? 1.0 : 0.0,
        spring: Motion.gentle,
        telemetryLabel: 'edge_panel_settle',
      );
    }
  }

  @override
  Widget build(BuildContext context) {
    ref.listen<(bool, bool)>(
      referenceShellProvider.select(
        (state) => (state.edgePanelVisible, state.edgePanelDragActive),
      ),
      (_, next) => _onPanelChanged(next),
    );
    ref.listen(
      referenceShellProvider.select((state) => state.oskShortcuts),
      (_, _) => _measure(),
    );

    return SizedBox.expand(
      child: Stack(
        fit: StackFit.expand,
        children: [
          Offstage(
            offstage: !_shown,
            child: TickerMode(
              enabled: _shown,
              child: Stack(
                fit: StackFit.expand,
                children: [
                  _EdgePanelScrollStrip(
                    enabled: _scrollReady,
                    thumb: widget.hints,
                  ),
                  RetainedTranslation(
                    translation: _translation,
                    child: const _EdgePanelSheet(),
                  ),
                ],
              ),
            ),
          ),
          _EdgePanelGestureTarget(pill: widget.hints),
        ],
      ),
    );
  }
}

class _EdgePanelGestureTarget extends ConsumerWidget {
  const _EdgePanelGestureTarget({required this.pill});

  /// A pill like the home pill, on the same line, marks where the swipe
  /// starts: between the home pill's area and the right edge.
  final bool pill;

  static const double _pillWidth = 48;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final (edgePanelVisible, locked) = ref.watch(
      referenceShellProvider.select(
        (state) => (state.edgePanelVisible, state.lockLayerVisible),
      ),
    );
    final controller = ref.read(referenceShellProvider.notifier);
    final size = MediaQuery.sizeOf(context);
    final target = ReferenceShellMetrics.edgePanelGestureRect(size);
    return Positioned(
      right: 0,
      bottom: ReferenceShellMetrics.gestureBottomInset,
      width: target.width,
      height: ReferenceShellMetrics.edgePanelGestureHeight,
      child: TextFieldTapRegion(
        child: IgnorePointer(
          ignoring: edgePanelVisible,
          child: GestureDetector(
            behavior: HitTestBehavior.opaque,
            onVerticalDragStart: (_) => controller.startEdgePanelDrag(),
            onVerticalDragUpdate: (details) {
              controller.updateEdgePanelDrag(Offset(0.0, details.delta.dy));
            },
            onVerticalDragEnd: (details) {
              controller.endEdgePanelDrag(details.primaryVelocity ?? 0.0);
            },
            onVerticalDragCancel: () => controller.endEdgePanelDrag(0.0),
            child: !pill || edgePanelVisible || locked
                ? const SizedBox.expand()
                : Stack(
                    children: [
                      Positioned(
                        left: target.width / 2 - _pillWidth / 2,
                        bottom:
                            ReferenceShellMetrics.gesturePillCentre -
                            ReferenceShellMetrics.gestureBottomInset -
                            PillLiquid.restThickness / 2,
                        width: _pillWidth,
                        height: PillLiquid.restThickness,
                        child: DecoratedBox(
                          decoration: BoxDecoration(
                            color: context.shellColors.gesturePill,
                            borderRadius: BorderRadius.circular(
                              PillLiquid.restThickness / 2,
                            ),
                          ),
                        ),
                      ),
                    ],
                  ),
          ),
        ),
      ),
    );
  }
}

/// Whether the person has lifted the view with the keyboard's handle in this
/// session. Until then the handle shows that it moves.
final keyboardHandleUsedProvider = NotifierProvider<KeyboardHandleUsed, bool>(
  KeyboardHandleUsed.new,
);

class KeyboardHandleUsed extends Notifier<bool> {
  @override
  bool build() => false;

  void markUsed() {
    if (!state) state = true;
  }
}

class _EdgePanelScrollStrip extends ConsumerWidget {
  const _EdgePanelScrollStrip({required this.enabled, required this.thumb});

  final bool enabled;

  /// A thumb that rides under the finger as it lifts the view.
  final bool thumb;

  static const double _thumbWidth = 8;
  static const double _thumbLength = 72;

  /// Between the thumb at rest and the keyboard's top edge.
  static const double _thumbRest = 12;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final (edgePanelVisible, shortcuts) = ref.watch(
      referenceShellProvider.select(
        (state) => (state.edgePanelVisible, state.oskShortcuts),
      ),
    );
    if (!edgePanelVisible || !enabled) {
      return const SizedBox.expand();
    }

    final controller = ref.read(referenceShellProvider.notifier);
    final size = MediaQuery.sizeOf(context);
    final panelHeight = ReferenceShellMetrics.edgePanelHeight(
      size,
      shortcuts: shortcuts,
    );

    return Positioned(
      top: 0,
      right: 0,
      bottom: panelHeight,
      width: ReferenceShellMetrics.edgePanelScrollStripWidth,
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        // The content follows the finger: up lifts it from under the
        // keyboard.
        onVerticalDragStart: (_) {
          ref.read(keyboardHandleUsedProvider.notifier).markUsed();
          controller.startEdgePanelViewportScroll();
        },
        onVerticalDragUpdate: (details) {
          controller.updateEdgePanelViewportScroll(
            -details.delta.dy * ReferenceShellMetrics.edgePanelScrollMultiplier,
            panelHeight,
          );
        },
        onVerticalDragEnd: (_) => controller.endEdgePanelViewportScroll(),
        onVerticalDragCancel: () => controller.endEdgePanelViewportScroll(),
        child: thumb ? const _ScrollThumb() : const SizedBox.expand(),
      ),
    );
  }
}

class _ScrollThumb extends ConsumerStatefulWidget {
  const _ScrollThumb();

  /// How far the thumb rises to show that it moves.
  static const double _nudgeHeight = 28;

  @override
  ConsumerState<_ScrollThumb> createState() => _ScrollThumbState();
}

/// The thumb appears once the keyboard has settled. When the keyboard covers
/// an application that does not lay itself out around it, and the handle has
/// not been used yet, the thumb rises and settles once to show that it lifts
/// the view.
class _ScrollThumbState extends ConsumerState<_ScrollThumb>
    with SingleTickerProviderStateMixin {
  late final AnimationController _nudge = AnimationController(
    vsync: this,
    duration: const Duration(milliseconds: 900),
  );
  late final Animation<double> _lift = TweenSequence<double>([
    TweenSequenceItem(
      tween: Tween(
        begin: 0.0,
        end: _ScrollThumb._nudgeHeight,
      ).chain(CurveTween(curve: Curves.easeOutCubic)),
      weight: 40,
    ),
    TweenSequenceItem(
      tween: Tween(
        begin: _ScrollThumb._nudgeHeight,
        end: 0.0,
      ).chain(CurveTween(curve: Curves.easeInOutCubic)),
      weight: 60,
    ),
  ]).animate(_nudge);

  late final ValueListenable<double> _scroll = ref
      .read(referenceShellProvider.notifier)
      .edgePanelViewportScroll;
  late final Listenable _thumbMotion = Listenable.merge([_lift, _scroll]);

  @override
  void initState() {
    super.initState();
    final state = ref.read(referenceShellProvider);
    final covers = !state.primaryWindowHandlesKeyboard;
    if (covers &&
        _scroll.value == 0.0 &&
        !ref.read(keyboardHandleUsedProvider)) {
      _nudge.forward();
    }
  }

  @override
  void dispose() {
    _nudge.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final color = context.shellColors.gesturePill.withValues(alpha: 0.85);
    return AnimatedBuilder(
      animation: _thumbMotion,
      builder: (context, child) => Stack(
        children: [
          Positioned(
            right:
                (ReferenceShellMetrics.edgePanelScrollStripWidth -
                    _EdgePanelScrollStrip._thumbWidth) /
                2,
            bottom:
                _EdgePanelScrollStrip._thumbRest +
                _scroll.value /
                    ReferenceShellMetrics.edgePanelScrollMultiplier +
                _lift.value,
            width: _EdgePanelScrollStrip._thumbWidth,
            height: _EdgePanelScrollStrip._thumbLength,
            child: child!,
          ),
        ],
      ),
      child: DecoratedBox(
        decoration: BoxDecoration(
          color: color,
          borderRadius: BorderRadius.circular(
            _EdgePanelScrollStrip._thumbWidth / 2,
          ),
        ),
      ),
    );
  }
}

class _EdgePanelSheet extends ConsumerWidget {
  const _EdgePanelSheet();

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final size = MediaQuery.sizeOf(context);
    final shortcuts = ref.watch(
      referenceShellProvider.select((state) => state.oskShortcuts),
    );
    final panelHeight = ReferenceShellMetrics.edgePanelHeight(
      size,
      shortcuts: shortcuts,
    );

    return Align(
      alignment: Alignment.bottomCenter,
      child: SizedBox(
        width: double.infinity,
        height: panelHeight,
        child: const _EdgePanelContent(),
      ),
    );
  }
}

/// The keyboard's top edge, above the suggestions: dragging it or the
/// suggestion strip directly below it down closes the keyboard. Keys never
/// move the sheet, so a key touch that wanders still types.
class _EdgePanelHandle extends ConsumerWidget {
  const _EdgePanelHandle();

  static const double _pillWidth = 44;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final controller = ref.read(referenceShellProvider.notifier);
    return GestureDetector(
      behavior: HitTestBehavior.opaque,
      onVerticalDragStart: (_) => controller.startEdgePanelDrag(),
      onVerticalDragUpdate: (details) {
        controller.updateEdgePanelDrag(Offset(0.0, details.delta.dy));
      },
      onVerticalDragEnd: (details) {
        controller.endEdgePanelDrag(details.primaryVelocity ?? 0.0);
      },
      onVerticalDragCancel: () => controller.endEdgePanelDrag(0.0),
      child: SizedBox(
        height: ReferenceShellMetrics.oskHandleHeight,
        child: Center(
          child: Container(
            width: _pillWidth,
            height: PillLiquid.restThickness,
            decoration: BoxDecoration(
              color: context.shellColors.gesturePill.withValues(alpha: 0.6),
              borderRadius: BorderRadius.circular(PillLiquid.restThickness / 2),
            ),
          ),
        ),
      ),
    );
  }
}

class _EdgePanelContent extends ConsumerWidget {
  const _EdgePanelContent();

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final bridge = ref.read(denialBridgeProvider);
    final haptics = ref.read(hapticsServiceProvider);
    final (vibrate, swipeVibrate, osk) = ref.watch(
      shellSettingsProvider.select(
        (settings) => (
          settings.sound.keyboardVibration,
          settings.sound.swipeVibration,
          settings.osk,
        ),
      ),
    );
    final shortcuts = ref.watch(
      referenceShellProvider.select((state) => state.oskShortcuts),
    );
    final controller = ref.read(referenceShellProvider.notifier);
    final keyboard =
        ref.watch(
          keyboardConfigurationProvider.select((state) => state.configuration),
        ) ??
        const DenialKeyboardConfiguration.defaults();
    final layout = keyboard.active;
    final settingsController = ref.read(shellSettingsProvider.notifier);
    final theme = ShellTheme.of(context);
    // The keys sit beside the clipped glass, not in it: key popups rise
    // above the panel's top edge.
    return Stack(
      fit: StackFit.expand,
      clipBehavior: Clip.none,
      children: [
        ShellBackdropBlur(
          separateChild: true,
          blur: theme.effectivePanelOpacity < 1.0,
          borderRadius: BorderRadius.vertical(
            top: Radius.circular(theme.panelRadius),
          ),
          child: DecoratedBox(
            decoration: BoxDecoration(
              color: theme.panelColor(context.shellColors.panelBackground),
              border: Border(
                top: BorderSide(color: context.shellColors.hairline, width: 1),
              ),
            ),
          ),
        ),
        // Keep OSK presses inside the focused EditableText tap group. A
        // keyboard key must not look like an outside tap and retire the
        // editor before its command is delivered.
        TextFieldTapRegion(
          child: Column(
            children: [
              const _EdgePanelHandle(),
              Expanded(
                child: RepaintBoundary(
                  child: ShellOskPanel(
                    layout: oskLetterLayout(layout.layout, layout.variant),
                    layoutName: osk.predictionLanguageLabel,
                    onNextLayout: osk.canCyclePredictionLanguage
                        ? settingsController.cycleOskPredictionLanguage
                        : null,
                    onKeyDown: vibrate ? haptics.tick : null,
                    onSwipeKey: vibrate && swipeVibrate
                        ? haptics.textureTick
                        : null,
                    autocorrect: osk.autocorrect,
                    showKeyPopup: osk.keyPopup,
                    onKey: (intent) => _sendOskIntent(bridge, intent),
                    shortcuts: shortcuts,
                    onShortcutsChanged: controller.setOskShortcuts,
                    onStripDragStart: controller.startEdgePanelDrag,
                    onStripDragUpdate: (dy) =>
                        controller.updateEdgePanelDrag(Offset(0.0, dy)),
                    onStripDragEnd: controller.endEdgePanelDrag,
                    onStripDragCancel: () => controller.endEdgePanelDrag(0.0),
                    textInputStates: bridge.textInputStates,
                    predictions: bridge.textPredictions,
                    onPredict: (word) => bridge.requestTextPrediction(
                      serial: word.serial,
                      word: word.word,
                      touchX: word.touchX,
                      touchY: word.touchY,
                      manualCapital: word.manualCapital,
                    ),
                    onSwipe: (swipe) => bridge.requestSwipePrediction(
                      serial: swipe.serial,
                      x: swipe.x,
                      y: swipe.y,
                      milliseconds: swipe.milliseconds,
                    ),
                    inputMethodPanels: bridge.inputMethodPanels,
                    inputMethodPanel: bridge.currentInputMethodPanel,
                    onInputMethod: bridge.switchInputMethod,
                    onCandidate: bridge.selectInputMethodCandidate,
                    onCandidatePage: (forward) =>
                        bridge.turnInputMethodPage(forward: forward),
                  ),
                ),
              ),
            ],
          ),
        ),
      ],
    );
  }

  void _sendOskIntent(DenialBridge bridge, ShellOskKeyIntent intent) {
    // Alt is held around the key; Ctrl travels with it.
    if (intent.alt) bridge.pressKeyboardKey('Alt');
    switch (intent.action) {
      case ShellOskKeyAction.text:
        bridge.sendKeyboardText(intent.text ?? '');
      case ShellOskKeyAction.key:
        bridge.sendKeyboardKey(intent.key ?? '', ctrl: intent.ctrl);
      case ShellOskKeyAction.space:
        if (intent.ctrl || intent.alt) {
          bridge.sendKeyboardKey(intent.key ?? 'space', ctrl: intent.ctrl);
        } else {
          bridge.sendKeyboardText(' ');
        }
      case ShellOskKeyAction.backspace:
        bridge.sendKeyboardKey(intent.key ?? 'BackSpace', ctrl: intent.ctrl);
      case ShellOskKeyAction.enter:
        bridge.sendKeyboardKey(intent.key ?? 'Return', ctrl: intent.ctrl);
      case ShellOskKeyAction.replace:
        bridge.sendKeyboardReplace(intent.replaced ?? '', intent.text ?? '');
    }
    if (intent.alt) bridge.releaseKeyboardKey('Alt');
  }
}
