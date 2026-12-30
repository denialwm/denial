import 'package:denial_desktop/src/state/status_bar_height.dart';

import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/motion.dart' show Motion, springTo;
import 'package:denial_flutter_sdk/rendering.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'mobile_app_switch_motion.dart';

/// The app in front, filling the screen at rest. Whenever the apps move,
/// the app deck draws them instead and this stage stays laid out but
/// transparent, so the app keeps its surface and backdrop.
///
/// A window opened over apps, such as a dialog, draws over them: [behind]
/// holds them, the farthest first.
///
/// Direct app-to-app switches (one app opening another, or waking an already
/// running app in the background) run a short depth handoff here so they do
/// not hard-cut. Transitions already driven by home's flight layer or the app
/// deck leave this stage untouched.
class MobilePrimaryWindowStage extends ConsumerStatefulWidget {
  const MobilePrimaryWindowStage({
    super.key,
    required this.currentWindow,
    this.behind = const <DenialWindow>[],
    required this.opacity,
    this.resizeApps = false,
    this.lookupWindow,
    this.animateInitial = false,
    this.onArrival,
  });

  final DenialWindow currentWindow;
  final List<DenialWindow> behind;
  final double opacity;

  /// `osk.resizeApps`: deniald resizes the app above the keyboard, so an app
  /// it leaves in place is drawn at the screen's width from the top, never
  /// stretched to cover the keys.
  final bool resizeApps;

  /// Resolves the live snapshot of a window by `objectId`, or `null` once the
  /// window has closed and its last frame has been released.
  final DenialWindow? Function(int objectId)? lookupWindow;

  /// Animates the first window into place when it appeared directly (for
  /// example from a notification on Home) without a home-icon flight or deck
  /// transition already owning it.
  final bool animateInitial;

  /// Told how far the app in front has come in, 0 to 1, when it did not come
  /// by a home-icon flight or the deck.
  final ValueChanged<double>? onArrival;

  @override
  ConsumerState<MobilePrimaryWindowStage> createState() =>
      _MobilePrimaryWindowStageState();
}

class _MobilePrimaryWindowStageState
    extends ConsumerState<MobilePrimaryWindowStage>
    with SingleTickerProviderStateMixin {
  /// Unhurried, near-critically damped spring (~440 ms settle) so app-to-app
  /// depth handoffs breathe with physical weight while staying responsive.
  static const SpringDescription _switchSpring = SpringDescription(
    mass: 1.0,
    stiffness: 185.0,
    damping: 26.5,
  );

  late final AnimationController _switchProgress =
      AnimationController(vsync: this, value: 1.0)
        ..addListener(_reportArrival)
        ..addStatusListener(_onSwitchStatus);

  /// The arrival [_switchProgress] started from. Only the first app comes
  /// from home; a switch in mid-arrival goes on from there.
  double _arrivedFrom = 1.0;

  double get _arrival =>
      _arrivedFrom + (1.0 - _arrivedFrom) * _switchProgress.value;

  void _reportArrival() => widget.onArrival?.call(_arrival);

  bool _initialized = false;
  DenialWindow? _outgoing;
  MobileAppSwitchStyle _style = MobileAppSwitchStyle.none;

  void _onSwitchStatus(AnimationStatus status) {
    if ((status == AnimationStatus.completed ||
            status == AnimationStatus.dismissed) &&
        _switchProgress.value >= 1.0 &&
        (_outgoing != null || _style != MobileAppSwitchStyle.none)) {
      setState(() {
        _outgoing = null;
        _style = MobileAppSwitchStyle.none;
      });
    }
  }

  void _startTransition({
    required DenialWindow? outgoing,
    required MobileAppSwitchStyle style,
  }) {
    _outgoing = outgoing;
    _style = style;
    _switchProgress.stop(canceled: true);
    _arrivedFrom = style == MobileAppSwitchStyle.enter ? 0.0 : _arrival;
    _switchProgress.value = 0.0;
    springTo(
      _switchProgress,
      1.0,
      spring: _switchSpring,
      telemetryLabel: 'mobile_app_switch',
    );
  }

  void _clearTransition() {
    if (_outgoing != null ||
        _style != MobileAppSwitchStyle.none ||
        _switchProgress.value != 1.0 ||
        _switchProgress.isAnimating) {
      _outgoing = null;
      _style = MobileAppSwitchStyle.none;
      // The app itself is in place at once. An arrival runs on: the home
      // wallpaper still follows it.
      if (_switchProgress.isAnimating && _arrival < 1.0) return;
      _switchProgress
        ..stop(canceled: true)
        ..value = 1.0;
    }
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    if (!_initialized) {
      _initialized = true;
      if (widget.animateInitial &&
          widget.opacity > 0.0 &&
          !MediaQuery.disableAnimationsOf(context)) {
        _startTransition(outgoing: null, style: MobileAppSwitchStyle.enter);
      }
    }
  }

  @override
  void didUpdateWidget(MobilePrimaryWindowStage oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.opacity <= 0.0) {
      _clearTransition();
      return;
    }
    if (oldWidget.currentWindow.objectId != widget.currentWindow.objectId) {
      final isTransientToggle =
          widget.behind.any(
            (app) => app.objectId == oldWidget.currentWindow.objectId,
          ) ||
          oldWidget.behind.any(
            (app) => app.objectId == widget.currentWindow.objectId,
          );
      final liveOutgoing = widget.lookupWindow != null
          ? widget.lookupWindow!(oldWidget.currentWindow.objectId)
          : oldWidget.currentWindow;
      final style = selectMobileAppSwitchStyle(
        wasVisible: oldWidget.opacity > 0.0,
        isVisible: widget.opacity > 0.0,
        animationsDisabled: MediaQuery.disableAnimationsOf(context),
        isTransientToggle: isTransientToggle,
        outgoingStillOpen: liveOutgoing != null,
      );
      if (style == MobileAppSwitchStyle.none) {
        _clearTransition();
        return;
      }
      _startTransition(
        outgoing: style == MobileAppSwitchStyle.handoff ? liveOutgoing : null,
        style: style,
      );
    } else if (_outgoing != null && widget.lookupWindow != null) {
      _outgoing = widget.lookupWindow!(_outgoing!.objectId);
    }
  }

  @override
  void dispose() {
    _switchProgress
      ..removeStatusListener(_onSwitchStatus)
      ..dispose();
    widget.onArrival?.call(1.0);
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final window = widget.currentWindow;
    final windowRadius = context.shellTheme.windowRadius;
    final contentPadding = EdgeInsets.only(
      top: statusBarHeightOf(context, ref),
    );
    // The parent chain stays stable whether the deck or the stage shows the
    // app, and across app-switch transitions: rebuilding it would recreate a
    // transparent app's glass.
    return Opacity(
      opacity: widget.opacity,
      child: AnimatedBuilder(
        animation: _switchProgress,
        builder: (context, _) {
          final frame = sampleMobileAppSwitch(
            _style,
            _switchProgress.value,
            windowRadius: windowRadius,
          );
          final outgoing = _outgoing;
          final liveOutgoing = outgoing == null
              ? null
              : widget.lookupWindow != null
              ? widget.lookupWindow!(outgoing.objectId)
              : outgoing;
          final outTransform =
              (frame.outgoingScale == 1.0 && frame.outgoingOffsetY == 0.0)
              ? Matrix4.identity()
              : (Matrix4.diagonal3Values(
                  frame.outgoingScale,
                  frame.outgoingScale,
                  1.0,
                )..setTranslationRaw(0.0, frame.outgoingOffsetY, 0.0));
          final outRadius = frame.outgoingRadius > 0.05
              ? BorderRadius.circular(frame.outgoingRadius)
              : BorderRadius.zero;
          final inTransform =
              (frame.incomingScale == 1.0 && frame.incomingOffsetY == 0.0)
              ? Matrix4.identity()
              : (Matrix4.diagonal3Values(
                  frame.incomingScale,
                  frame.incomingScale,
                  1.0,
                )..setTranslationRaw(0.0, frame.incomingOffsetY, 0.0));
          final inRadius = frame.incomingRadius > 0.05
              ? BorderRadius.circular(frame.incomingRadius)
              : BorderRadius.zero;
          final shadowAlpha = window.isOpaque ? frame.incomingShadowAlpha : 0.0;

          return Stack(
            fit: StackFit.expand,
            children: [
              if (liveOutgoing != null && frame.outgoingOpacity > 0.001)
                IgnorePointer(
                  child: Opacity(
                    opacity: frame.outgoingOpacity,
                    child: Transform(
                      alignment: Alignment.center,
                      transform: outTransform,
                      child: Stack(
                        fit: StackFit.expand,
                        children: [
                          WindowContentRect(
                            key: ValueKey<int>(liveOutgoing.objectId),
                            contentPadding: contentPadding,
                            window: liveOutgoing,
                            borderRadius: outRadius,
                            fitWidth:
                                widget.resizeApps && liveOutgoing.keyboardInset,
                          ),
                          if (frame.outgoingDimAlpha > 0.0)
                            DecoratedBox(
                              decoration: BoxDecoration(
                                color: Color.fromRGBO(
                                  0,
                                  0,
                                  0,
                                  frame.outgoingDimAlpha,
                                ),
                                borderRadius: outRadius,
                              ),
                            ),
                        ],
                      ),
                    ),
                  ),
                ),
              for (final app in widget.behind)
                WindowContentRect(
                  contentPadding: contentPadding,
                  key: ValueKey<int>(app.objectId),
                  window: app,
                  fitWidth: widget.resizeApps && app.keyboardInset,
                ),
              Opacity(
                opacity: frame.incomingOpacity,
                child: Transform(
                  alignment: Alignment.center,
                  transform: inTransform,
                  child: DecoratedBox(
                    decoration: shadowAlpha > 0.001
                        ? BoxDecoration(
                            borderRadius: inRadius,
                            boxShadow: <BoxShadow>[
                              BoxShadow(
                                color: Color.fromRGBO(0, 0, 0, shadowAlpha),
                                blurRadius: 36.0,
                                spreadRadius: -4.0,
                                offset: const Offset(0.0, 14.0),
                              ),
                            ],
                          )
                        : const BoxDecoration(),
                    child: _KeyboardResizeMotion(
                      key: ValueKey<int>(window.objectId),
                      window: window,
                      borderRadius: inRadius,
                      contentPadding: contentPadding,
                      fitWidth: widget.resizeApps && window.keyboardInset,
                      // Glass would hide the apps it opened over.
                      applyBackdrop: widget.behind.isEmpty,
                    ),
                  ),
                ),
              ),
            ],
          );
        },
      ),
    );
  }
}

/// The app in front. An app deniald resizes above the keyboard changes size
/// once; its texture then springs from the height it had to the new one, so
/// the change does not snap. The client is never resized during the motion.
class _KeyboardResizeMotion extends StatefulWidget {
  const _KeyboardResizeMotion({
    super.key,
    required this.window,
    required this.contentPadding,
    required this.fitWidth,
    required this.applyBackdrop,
    this.borderRadius = BorderRadius.zero,
  });

  final DenialWindow window;
  final EdgeInsets contentPadding;
  final bool fitWidth;
  final bool applyBackdrop;
  final BorderRadius borderRadius;

  @override
  State<_KeyboardResizeMotion> createState() => _KeyboardResizeMotionState();
}

class _KeyboardResizeMotionState extends State<_KeyboardResizeMotion>
    with SingleTickerProviderStateMixin {
  /// The drawn height per width.
  late final AnimationController _aspect = AnimationController.unbounded(
    vsync: this,
    value: _aspectOf(widget.window),
  );

  static double _aspectOf(DenialWindow window) =>
      window.surfaceWidth > 0 && window.surfaceHeight > 0
      ? window.surfaceHeight / window.surfaceWidth
      : window.width > 0 && window.height > 0
      ? window.height / window.width
      : 0.0;

  @override
  void didUpdateWidget(_KeyboardResizeMotion oldWidget) {
    super.didUpdateWidget(oldWidget);
    final target = _aspectOf(widget.window);
    if (target == _aspectOf(oldWidget.window)) return;
    if (!widget.fitWidth || !oldWidget.fitWidth || target == 0.0) {
      _aspect
        ..stop()
        ..value = target;
      return;
    }
    springTo(
      _aspect,
      target,
      spring: Motion.gentle,
      telemetryLabel: 'keyboard_resize',
    );
  }

  @override
  void dispose() {
    _aspect.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    // The rect is always built here, so the app's parent chain does not
    // change when the setting does.
    return AnimatedBuilder(
      animation: _aspect,
      builder: (context, _) => WindowContentRect(
        contentPadding: widget.contentPadding,
        window: widget.window,
        borderRadius: widget.borderRadius,
        fitWidth: widget.fitWidth,
        heightPerWidth: widget.fitWidth && _aspect.value > 0.0
            ? _aspect.value
            : null,
        active: true,
        applyBackdrop: widget.applyBackdrop,
      ),
    );
  }
}
