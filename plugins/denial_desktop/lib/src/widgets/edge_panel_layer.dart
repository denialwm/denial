import 'package:denial_desktop/src/state/reference_shell_controller.dart';
import 'package:denial_desktop/src/state/reference_shell_metrics.dart';

import 'package:flutter/foundation.dart' show ValueListenable;
import 'package:flutter/scheduler.dart' show SchedulerBinding;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/settings.dart' show shellSettingsProvider;
import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/system_services.dart';
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';

import '../desktop/desk_keyboard_swipe.dart';
import 'gesture_pill_tuck.dart';
import 'liquid_pill.dart';
import 'sampled_ink.dart';
import 'osk/shell_osk_host.dart';
import '../state/input_deck.dart';
import '../state/osk_shape.dart';

import 'package:denial_flutter_sdk/rendering.dart';
import 'package:denial_flutter_sdk/effects.dart';

/// Keeps the software keyboard above applications and shell surfaces,
/// including the compositor-owned lock screen.
class SystemKeyboardLayer extends ConsumerWidget {
  const SystemKeyboardLayer({this.hints = false, super.key});

  /// Shows where the opening swipe starts, and the scroll strip's thumb
  /// while the keyboard is open: the phone's, beside its home pill. The
  /// desktop's shows only the pill, on a touch screen
  /// ([deskKeyboardSwipeProvider]).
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
    final shape = ref.watch(oskShapeProvider);
    return LayoutBuilder(
      builder: (context, constraints) {
        _panelHeight = ReferenceShellMetrics.edgePanelHeight(
          constraints.biggest,
          shortcuts: shortcuts,
          shape: shape,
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
  late final ValueListenable<double> _extent;

  @override
  void initState() {
    super.initState();
    _extent = ref.read(referenceShellProvider.notifier).edgePanelExtent
      ..addListener(_sync);
  }

  void _sync() {
    final keys = _extent.value + widget.gap - widget.clearance;
    _translation.value = Offset(0, keys > 0 ? -keys : 0);
  }

  @override
  void dispose() {
    _extent.removeListener(_sync);
    _translation.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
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
  late final ReferenceShellController _shell;
  late final ValueListenable<double> _drag;
  late final ValueListenable<double> _sink;
  final _translation = ValueNotifier(Offset.zero);
  late final AppLifecycleListener _lifecycle;
  double _panelHeight = 0;
  bool _shown = false;
  bool _scrollReady = false;

  /// The keyboard height last reported to applications laid out around it.
  int? _reportedHeight;

  @override
  void initState() {
    super.initState();
    final state = ref.read(referenceShellProvider);
    _shell = ref.read(referenceShellProvider.notifier);
    _drag = _shell.edgePanelDrag..addListener(_followDrag);
    _sink = _shell.edgePanelSink..addListener(_updateTranslation);
    _controller = AnimationController.unbounded(
      vsync: this,
      value: state.edgePanelVisible ? 1.0 : _drag.value,
    )..addListener(_updatePresentation);
    _shown = unit(_controller.value) > 0.001;
    _scrollReady = unit(_controller.value) >= 0.98;
    _lifecycle = AppLifecycleListener(onHide: _settleUnseen);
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

  /// Nothing moves while every screen is dark: the keyboard is where it
  /// belongs at once, not still on its way there in the first frame after.
  void _settleUnseen() {
    _controller.stop();
    _controller.value = ref.read(referenceShellProvider).edgePanelVisible
        ? 1.0
        : 0.0;
  }

  /// The view, the shortcut row or the user's shape changed the keyboard's
  /// height.
  void _measure() {
    final state = ref.read(referenceShellProvider);
    _panelHeight = ReferenceShellMetrics.edgePanelHeight(
      MediaQuery.sizeOf(context),
      shortcuts: state.oskShortcuts,
      shape: ref.read(oskShapeProvider),
    );
    _updateTranslation();
    _reportMotion(state.edgePanelVisible);
  }

  @override
  void dispose() {
    _drag.removeListener(_followDrag);
    _sink.removeListener(_updateTranslation);
    _lifecycle.dispose();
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
    final extent = _panelHeight * unit(_controller.value);
    _shell.reportEdgePanelExtent(extent);
    _translation.value = Offset(0, _panelHeight - extent + _sink.value);
  }

  void _updatePresentation() {
    _updateTranslation();
    final progress = unit(_controller.value);
    if (progress == 0) _shell.sinkEdgePanel(0);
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
      if (!visible && _sink.value >= _panelHeight) {
        // It left with the sheet it was on: nothing is left to slide.
        _controller.stop();
        _controller.value = 0;
        return;
      }
      if (!SchedulerBinding.instance.framesEnabled) {
        _settleUnseen();
        return;
      }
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
    ref.listen(oskShapeProvider, (_, _) => _measure());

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
          _EdgePanelGestureTarget(phone: widget.hints),
        ],
      ),
    );
  }
}

class _EdgePanelGestureTarget extends ConsumerStatefulWidget {
  const _EdgePanelGestureTarget({required this.phone});

  /// On the phone a pill like the home pill, on the same line, marks where
  /// the swipe starts: only on the pill, between the home pill's area and
  /// the right edge. On the desktop [deskKeyboardSwipeProvider] says whether
  /// and where a pill marks it.
  final bool phone;

  @override
  ConsumerState<_EdgePanelGestureTarget> createState() =>
      _EdgePanelGestureTargetState();
}

class _EdgePanelGestureTargetState
    extends ConsumerState<_EdgePanelGestureTarget> {
  /// The swipe started while the pills were tucked away for a full-screen
  /// app: it only brings them back.
  bool _revealing = false;

  /// The sampled band's height, centred on the pill.
  static const double _sampleHeight = 20;

  @override
  Widget build(BuildContext context) {
    final desk = widget.phone ? null : ref.watch(deskKeyboardSwipeProvider);
    final pill = desk?.pill ?? true;
    final bar = desk?.bar ?? 0;
    final (edgePanelVisible, locked, tucked) = ref.watch(
      referenceShellProvider.select(
        (state) => (
          state.edgePanelVisible,
          state.lockLayerVisible,
          desk == null
              ? state.gesturePillsTucked
              : desk.tucks &&
                    !state.gesturePillsRevealed &&
                    !state.edgePanelEngaged,
        ),
      ),
    );
    // On the lock screen only a typed password has the keyboard: without its
    // field a swipe here is the lock screen's. The phone's PIN has a pad.
    final offered =
        !ref.watch(referenceShellProvider.select((state) => state.locked)) ||
        ref.watch(
          authenticationProvider.select(
            (state) => switch (state.prompt) {
              final prompt? =>
                prompt.requiresResponse && !(widget.phone && prompt.isPin),
              null => false,
            },
          ),
        );
    final pillHidden = ref.watch(
      shellSettingsProvider.select(
        (settings) => settings.appearance.hideGesturePills,
      ),
    );
    final controller = ref.read(referenceShellProvider.notifier);
    final size = MediaQuery.sizeOf(context);
    final target = ReferenceShellMetrics.edgePanelGestureRect(size, bar: bar);
    return Positioned(
      left: target.left,
      bottom: ReferenceShellMetrics.gestureBottomInset,
      width: target.width,
      height: target.height,
      child: TapRegion(
        groupId: EditableText,
        behavior: HitTestBehavior.translucent,
        child: IgnorePointer(
          ignoring: edgePanelVisible || !offered,
          child: Listener(
            onPointerDown: (_) => controller.holdGesturePills(true),
            onPointerUp: (_) => controller.holdGesturePills(false),
            onPointerCancel: (_) => controller.holdGesturePills(false),
            child: GestureDetector(
              behavior: HitTestBehavior.translucent,
              onVerticalDragStart: (_) {
                // On the desktop the app in front may be on another output.
                _revealing =
                    (desk?.tucks ?? true) &&
                    ref.read(referenceShellProvider).gesturePillsTucked;
                if (_revealing) {
                  controller.revealGesturePills();
                  return;
                }
                controller.startEdgePanelDrag();
              },
              onVerticalDragUpdate: (details) {
                if (_revealing) return;
                controller.updateEdgePanelDrag(Offset(0.0, details.delta.dy));
              },
              onVerticalDragEnd: (details) {
                if (_revealing) {
                  _revealing = false;
                  return;
                }
                controller.endEdgePanelDrag(details.primaryVelocity ?? 0.0);
              },
              onVerticalDragCancel: () {
                if (_revealing) {
                  _revealing = false;
                  return;
                }
                controller.endEdgePanelDrag(0.0);
              },
              child: Stack(
                children: [
                  // The pill's own strip is the swipe's alone. The bar under
                  // it keeps its taps.
                  Positioned(
                    left: 0,
                    right: 0,
                    top: 0,
                    bottom: bar - ReferenceShellMetrics.gestureBottomInset,
                    child: const AbsorbPointer(),
                  ),
                  if (pill && !pillHidden)
                    // The pill in the ink of what lies behind it, sampled as
                    // the home pill's in a band a little taller than the pill.
                    // Under the keyboard or the lock screen it keeps sampling,
                    // so it shows again in that ink.
                    Positioned(
                      left: 0,
                      bottom:
                          bar +
                          ReferenceShellMetrics.gesturePillCentre -
                          ReferenceShellMetrics.gestureBottomInset -
                          _sampleHeight / 2,
                      width: target.width,
                      height: _sampleHeight,
                      child: Visibility(
                        visible: !edgePanelVisible && !locked,
                        maintainState: true,
                        maintainAnimation: true,
                        child: SampledInk(
                          columns: 3,
                          fallback: context.shellColors.gesturePill,
                          builder: (context, ink, _) => Center(
                            child: SizedBox(
                              width: target.width,
                              height: PillLiquid.restThickness,
                              child: GesturePillTuck(
                                // With the bar under it gone or back, the
                                // pill is in its new place at once.
                                key: ValueKey(bar),
                                tucked: tucked,
                                child: DecoratedBox(
                                  decoration: BoxDecoration(
                                    color: ink,
                                    borderRadius: BorderRadius.circular(
                                      PillLiquid.restThickness / 2,
                                    ),
                                  ),
                                ),
                              ),
                            ),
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
    final (stripVisible, shortcuts) = ref.watch(
      referenceShellProvider.select(
        (state) => (state.keyboardScrollStripVisible, state.oskShortcuts),
      ),
    );
    if (!stripVisible || !enabled) {
      return const SizedBox.expand();
    }

    final controller = ref.read(referenceShellProvider.notifier);
    final size = MediaQuery.sizeOf(context);
    final panelHeight = ReferenceShellMetrics.edgePanelHeight(
      size,
      shortcuts: shortcuts,
      shape: ref.watch(oskShapeProvider),
    );

    return Positioned(
      top: 0,
      right: 0,
      bottom: panelHeight,
      width: ReferenceShellMetrics.edgePanelScrollStripWidth,
      child: GestureDetector(
        // The Back strip under the keyboard lies along the same edge: both
        // see the touch, and a swipe inward goes back while one up or down
        // scrolls.
        behavior: HitTestBehavior.translucent,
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
        child: thumb
            ? const IgnorePointer(child: _ScrollThumb())
            : const SizedBox.expand(),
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
  late final AnimationController _nudge = MotionController(
    vsync: this,
    duration: Motion.scaled(const Duration(milliseconds: 900)),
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
    final fallback = context.shellColors.gesturePill.withValues(alpha: 0.85);
    const length = _EdgePanelScrollStrip._thumbLength;
    // The ink is sampled over the column the thumb travels, which stays
    // still while the thumb moves, in rows; the rows under the thumb set it.
    return Stack(
      children: [
        Positioned(
          right:
              (ReferenceShellMetrics.edgePanelScrollStripWidth -
                  _EdgePanelScrollStrip._thumbWidth) /
              2,
          top: 0,
          bottom: 0,
          width: _EdgePanelScrollStrip._thumbWidth,
          child: LayoutBuilder(
            builder: (context, constraints) => AnimatedBuilder(
              animation: _thumbMotion,
              builder: (context, _) {
                final height = constraints.maxHeight;
                final bottom =
                    _EdgePanelScrollStrip._thumbRest +
                    _scroll.value /
                        ReferenceShellMetrics.edgePanelScrollMultiplier +
                    _lift.value;
                return SampledInk(
                  rows: 8,
                  fallback: fallback,
                  part: height > 0
                      ? Rect.fromLTRB(
                          0,
                          (height - bottom - length) / height,
                          1,
                          (height - bottom) / height,
                        )
                      : null,
                  builder: (context, ink, _) => Stack(
                    children: [
                      Positioned(
                        left: 0,
                        right: 0,
                        bottom: bottom,
                        height: length,
                        child: DecoratedBox(
                          decoration: BoxDecoration(
                            color: ink,
                            borderRadius: BorderRadius.circular(
                              _EdgePanelScrollStrip._thumbWidth / 2,
                            ),
                          ),
                        ),
                      ),
                    ],
                  ),
                );
              },
            ),
          ),
        ),
      ],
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
    final shape = ref.watch(oskShapeProvider);
    final panelHeight = ReferenceShellMetrics.edgePanelHeight(
      size,
      shortcuts: shortcuts,
      shape: shape,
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
    final pillHidden = ref.watch(
      shellSettingsProvider.select(
        (settings) => settings.appearance.hideGesturePills,
      ),
    );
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
          child: pillHidden
              ? null
              : Container(
                  width: _pillWidth,
                  height: PillLiquid.restThickness,
                  decoration: BoxDecoration(
                    color: context.shellColors.gesturePill.withValues(
                      alpha: 0.6,
                    ),
                    borderRadius: BorderRadius.circular(
                      PillLiquid.restThickness / 2,
                    ),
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
    final shortcuts = ref.watch(
      referenceShellProvider.select((state) => state.oskShortcuts),
    );
    final controller = ref.read(referenceShellProvider.notifier);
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
                  child: ShellOskHost(
                    shortcuts: shortcuts,
                    onShortcutsChanged: controller.setOskShortcuts,
                    onStripDragStart: controller.startEdgePanelDrag,
                    onStripDragUpdate: (dy) =>
                        controller.updateEdgePanelDrag(Offset(0.0, dy)),
                    onStripDragEnd: controller.endEdgePanelDrag,
                    onStripDragCancel: () => controller.endEdgePanelDrag(0.0),
                  ),
                ),
              ),
            ],
          ),
        ),
      ],
    );
  }
}
